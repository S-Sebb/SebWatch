//! GPUs on Windows, every vendor alike, from the counters Task Manager reads: PDH's `GPU Engine`
//! (each process's busy % on each engine), `GPU Process Memory` (its dedicated and shared
//! memory) and `GPU Adapter Memory` (each card's dedicated and shared memory in use). DXGI lists
//! the cards, their vendor, their dedicated memory and their shared system memory limit; the LUID
//! in each counter's instance name says
//! which card it is on. A process's or app's busy % is its busiest engine, its processes summed
//! per engine; a card's is the busiest engine summed over every process, as Task Manager has it.
//!
//! They are read every refresh: an Intel iGPU in D3 stayed asleep through them (#110, #118);
//! whether they wake a sleeping NVIDIA dGPU is unmeasured. NVML isn't used: under WDDM it has
//! no per-process memory, and everything shown comes from these counters.

use std::collections::{BTreeMap, HashMap};

use crate::model::{GroupKey, clean_gpu_name};

/// The dedicated memory from which a card gets the VRAM bar.
pub const VRAM_BAR_MIN: u64 = 1 << 30;

pub const NVIDIA: u32 = 0x10de;

/// A GPU as DXGI lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    /// High and low parts as one number.
    pub luid: u64,
    pub vendor: u32,
    /// Cleaned adapter model name from `DXGI_ADAPTER_DESC1::Description`.
    pub name: Option<String>,
    /// Its own memory, in bytes; a carve-out of RAM on an integrated GPU.
    pub dedicated: u64,
    /// Shared system memory limit, in bytes (`DXGI_ADAPTER_DESC1::SharedSystemMemory`).
    pub shared: u64,
}

impl Adapter {
    /// "Intel" or "AMD", None for NVIDIA (read apart) and other vendors.
    pub fn other_vendor(&self) -> Option<&'static str> {
        match self.vendor {
            0x8086 => Some("Intel"),
            0x1002 | 0x1022 => Some("AMD"),
            _ => None,
        }
    }
}

/// The counters' values at one collect, by instance name.
#[derive(Debug, Clone, Default)]
pub struct Counters {
    /// `GPU Engine(*)\Utilization Percentage`.
    pub engines: Vec<(String, f64)>,
    /// `GPU Process Memory(*)\Dedicated Usage`.
    pub process_dedicated: Vec<(String, u64)>,
    /// `GPU Process Memory(*)\Shared Usage`.
    pub process_shared: Vec<(String, u64)>,
    /// `GPU Adapter Memory(*)\Dedicated Usage`.
    pub adapter_dedicated: Vec<(String, u64)>,
    /// `GPU Adapter Memory(*)\Shared Usage`.
    pub adapter_shared: Vec<(String, u64)>,
}

/// One card's use.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub adapter: Adapter,
    /// Its busiest engine, every process summed, 0–100.
    pub busy_percent: f64,
    /// Its dedicated memory in use, by every process and the driver.
    pub dedicated_used: u64,
    /// Its shared system memory in use, by every process and the driver; `None` when no
    /// `GPU Adapter Memory(*)\Shared Usage` instance matched this card.
    pub shared_used: Option<u64>,
    pub apps: BTreeMap<GroupKey, AppUse>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AppUse {
    /// Its busiest engine, its processes summed per engine, 0–100.
    pub busy_percent: f64,
    pub dedicated: u64,
    /// Memory in RAM the card can reach.
    pub shared: u64,
}

/// What an instance name holds: `pid_<pid>_luid_0x<high>_0x<low>_phys_<n>_eng_<n>_engtype_<type>`,
/// or a leading part of it (`luid_…_phys_<n>` for an adapter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Instance {
    pid: Option<u32>,
    luid: u64,
    /// The physical adapter and engine, for engines.
    engine: Option<(u32, u32)>,
}

fn parse(name: &str) -> Option<Instance> {
    let mut parts = name.split('_');
    let (mut pid, mut luid, mut phys, mut eng) = (None, None, 0, None);
    let hex = |s: Option<&str>| u32::from_str_radix(s?.strip_prefix("0x")?, 16).ok();
    while let Some(key) = parts.next() {
        match key {
            "pid" => pid = Some(parts.next()?.parse().ok()?),
            "luid" => {
                let (high, low) = (hex(parts.next())?, hex(parts.next())?);
                luid = Some(u64::from(high) << 32 | u64::from(low));
            }
            "phys" => phys = parts.next()?.parse().ok()?,
            "eng" => eng = Some(parts.next()?.parse().ok()?),
            // The engine's type ends the name and may hold underscores.
            "engtype" => break,
            _ => return None,
        }
    }
    Some(Instance {
        pid,
        luid: luid?,
        engine: eng.map(|e| (phys, e)),
    })
}

/// Busy % by physical adapter and engine.
type Engines = HashMap<(u32, u32), f64>;

/// Each card's use from `counters`; processes outside `groups` (the kernel's) count for the
/// card but no app.
pub fn cards(
    adapters: &[Adapter],
    counters: &Counters,
    groups: &HashMap<u32, GroupKey>,
) -> Vec<Card> {
    // Busy % per engine: per card, and per app on each card.
    let mut device: HashMap<u64, Engines> = HashMap::new();
    let mut apps: HashMap<(u64, &GroupKey), Engines> = HashMap::new();
    for (name, percent) in &counters.engines {
        let Some(Instance {
            pid: Some(pid),
            luid,
            engine: Some(engine),
        }) = parse(name)
        else {
            continue;
        };
        *device.entry(luid).or_default().entry(engine).or_default() += percent;
        if let Some(group) = groups.get(&pid) {
            *apps
                .entry((luid, group))
                .or_default()
                .entry(engine)
                .or_default() += percent;
        }
    }
    let busiest = |engines: Option<&Engines>| {
        engines.map_or(0.0, |e| {
            e.values().fold(0.0, |a: f64, &b| a.max(b)).min(100.0)
        })
    };
    let mut memory: HashMap<(u64, &GroupKey), (u64, u64)> = HashMap::new();
    for (values, shared) in [
        (&counters.process_dedicated, false),
        (&counters.process_shared, true),
    ] {
        for (name, bytes) in values {
            let Some(Instance {
                pid: Some(pid),
                luid,
                ..
            }) = parse(name)
            else {
                continue;
            };
            if let Some(group) = groups.get(&pid) {
                let m = memory.entry((luid, group)).or_default();
                *if shared { &mut m.1 } else { &mut m.0 } += bytes;
            }
        }
    }
    let mut used: HashMap<u64, u64> = HashMap::new();
    for (name, bytes) in &counters.adapter_dedicated {
        if let Some(i) = parse(name) {
            *used.entry(i.luid).or_default() += bytes;
        }
    }
    let mut shared_used: HashMap<u64, u64> = HashMap::new();
    for (name, bytes) in &counters.adapter_shared {
        if let Some(i) = parse(name) {
            *shared_used.entry(i.luid).or_default() += bytes;
        }
    }
    adapters
        .iter()
        .map(|adapter| {
            let mut card_apps: BTreeMap<GroupKey, AppUse> = BTreeMap::new();
            for (&(luid, group), &(dedicated, shared)) in &memory {
                if luid == adapter.luid {
                    let app = card_apps.entry(group.clone()).or_default();
                    (app.dedicated, app.shared) = (dedicated, shared);
                }
            }
            for (&(luid, group), engines) in &apps {
                if luid == adapter.luid {
                    card_apps.entry(group.clone()).or_default().busy_percent =
                        busiest(Some(engines));
                }
            }
            Card {
                adapter: adapter.clone(),
                busy_percent: busiest(device.get(&adapter.luid)),
                dedicated_used: used.get(&adapter.luid).copied().unwrap_or(0),
                shared_used: shared_used.get(&adapter.luid).copied(),
                apps: card_apps,
            }
        })
        .collect()
}

/// Decodes a NUL-terminated UTF-16 `DXGI_ADAPTER_DESC1::Description` and strips `(R)`/`(TM)` noise.
pub fn adapter_name_from_wide(buf: &[u16]) -> Option<String> {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let raw = String::from_utf16_lossy(&buf[..len]);
    clean_gpu_name(&raw)
}

#[cfg(windows)]
pub use native::*;

#[cfg(windows)]
mod native {
    use std::ffi::c_void;
    use std::io;

    use windows_sys::Win32::Foundation::LUID;
    use windows_sys::core::{GUID, HRESULT};

    use super::{Adapter, Counters};
    use crate::windows::pdh::{PDH_FMT_DOUBLE, PDH_FMT_LARGE, Query};

    const PATHS: [&str; 5] = [
        r"\GPU Engine(*)\Utilization Percentage",
        r"\GPU Process Memory(*)\Dedicated Usage",
        r"\GPU Process Memory(*)\Shared Usage",
        r"\GPU Adapter Memory(*)\Dedicated Usage",
        r"\GPU Adapter Memory(*)\Shared Usage",
    ];

    /// The GPU counters' query. PDH expands the wildcards again at each collect, so processes
    /// started since show up without rebuilding it.
    pub struct GpuQuery(Query);

    impl GpuQuery {
        pub fn new() -> io::Result<Self> {
            Query::new(&PATHS).map(Self)
        }

        pub fn read(&mut self) -> io::Result<Counters> {
            self.0.collect()?;
            let large = |i| -> io::Result<Vec<(String, u64)>> {
                Ok(self
                    .0
                    .values(i, PDH_FMT_LARGE)?
                    .into_iter()
                    // SAFETY: PDH_FMT_LARGE fills `largeValue`.
                    .map(|(name, v)| (name, unsafe { v.Anonymous.largeValue }.max(0) as u64))
                    .collect())
            };
            Ok(Counters {
                engines: self
                    .0
                    .values(0, PDH_FMT_DOUBLE)?
                    .into_iter()
                    // SAFETY: PDH_FMT_DOUBLE fills `doubleValue`.
                    .map(|(name, v)| (name, unsafe { v.Anonymous.doubleValue }))
                    .collect(),
                process_dedicated: large(1)?,
                process_shared: large(2)?,
                adapter_dedicated: large(3)?,
                adapter_shared: large(4)?,
            })
        }
    }

    // DXGI is COM, which windows-sys leaves out: the few calls needed, by vtable slot.
    #[link(name = "dxgi")]
    unsafe extern "system" {
        fn CreateDXGIFactory1(riid: *const GUID, factory: *mut *mut c_void) -> HRESULT;
    }

    const IID_IDXGI_FACTORY1: GUID = GUID::from_u128(0x770aae78_f26f_4dba_a829_253c83d1b387);
    const DXGI_ERROR_NOT_FOUND: HRESULT = 0x887a0002_u32 as HRESULT;
    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
    /// Microsoft's Basic Render Driver.
    const MICROSOFT: u32 = 0x1414;

    #[repr(C)]
    struct AdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        luid: LUID,
        flags: u32,
    }

    /// Slot `n` of a COM object's vtable.
    unsafe fn slot(object: *mut c_void, n: usize) -> *const c_void {
        unsafe { *(*(object as *const *const *const c_void)).add(n) }
    }

    unsafe fn release(object: *mut c_void) {
        let release: unsafe extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(slot(object, 2)) };
        unsafe { release(object) };
    }

    /// The hardware GPUs, without Microsoft's software renderer.
    pub fn adapters() -> io::Result<Vec<Adapter>> {
        let mut factory = std::ptr::null_mut();
        // SAFETY: `factory` receives an IDXGIFactory1, released below.
        let hr = unsafe { CreateDXGIFactory1(&IID_IDXGI_FACTORY1, &mut factory) };
        if hr < 0 {
            return Err(io::Error::other(format!("CreateDXGIFactory1: {hr:#x}")));
        }
        type EnumAdapters1 =
            unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT;
        type GetDesc1 = unsafe extern "system" fn(*mut c_void, *mut AdapterDesc1) -> HRESULT;
        let mut found = Vec::new();
        for i in 0.. {
            let mut adapter = std::ptr::null_mut();
            // SAFETY: IDXGIFactory1::EnumAdapters1 is slot 12; it hands out an adapter we
            // release.
            let hr = unsafe {
                let enum_adapters: EnumAdapters1 = std::mem::transmute(slot(factory, 12));
                enum_adapters(factory, i, &mut adapter)
            };
            if hr == DXGI_ERROR_NOT_FOUND || hr < 0 {
                break;
            }
            // SAFETY: IDXGIAdapter1::GetDesc1 is slot 10 and fills `desc`.
            let desc = unsafe {
                let mut desc: AdapterDesc1 = std::mem::zeroed();
                let get_desc: GetDesc1 = std::mem::transmute(slot(adapter, 10));
                let hr = get_desc(adapter, &mut desc);
                release(adapter);
                (hr >= 0).then_some(desc)
            };
            let Some(d) = desc else { continue };
            if d.flags & DXGI_ADAPTER_FLAG_SOFTWARE != 0 || d.vendor_id == MICROSOFT {
                continue;
            }
            found.push(Adapter {
                luid: u64::from(d.luid.HighPart as u32) << 32 | u64::from(d.luid.LowPart),
                vendor: d.vendor_id,
                name: super::adapter_name_from_wide(&d.description),
                dedicated: d.dedicated_video_memory as u64,
                shared: d.shared_system_memory as u64,
            });
        }
        // SAFETY: created above, released once.
        unsafe { release(factory) };
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names_give_process_card_and_engine() {
        let engine = "pid_1234_luid_0x00000001_0x0000D1B5_phys_0_eng_3_engtype_Video_Decode";
        assert_eq!(
            parse(engine),
            Some(Instance {
                pid: Some(1234),
                luid: 1 << 32 | 0xd1b5,
                engine: Some((0, 3)),
            })
        );
        assert_eq!(
            parse("luid_0x00000000_0x00010A2C_phys_0"),
            Some(Instance {
                pid: None,
                luid: 0x10a2c,
                engine: None,
            })
        );
        assert_eq!(parse("_Total"), None);
        assert_eq!(parse("pid_12_phys_0"), None);
    }

    #[test]
    fn busy_is_the_busiest_engine_summed_per_engine() {
        let (nvidia, intel) = (0x0000_0000_0000_d1b5, 0x0000_0000_0001_0a2c);
        let adapters = [
            Adapter {
                luid: nvidia,
                vendor: NVIDIA,
                name: Some("NVIDIA GeForce RTX 4060 Laptop GPU".into()),
                dedicated: 6 << 30,
                shared: 8 << 30,
            },
            Adapter {
                luid: intel,
                vendor: 0x8086,
                name: Some("Intel Iris Xe Graphics".into()),
                dedicated: 128 << 20,
                shared: 8 << 30,
            },
        ];
        let engine = |pid, luid: u64, eng, percent| {
            let name = format!(
                "pid_{pid}_luid_0x00000000_0x{:08X}_phys_0_eng_{eng}_engtype_3D",
                luid
            );
            (name, percent)
        };
        let memory = |pid, luid: u64, bytes| {
            (
                format!("pid_{pid}_luid_0x00000000_0x{luid:08X}_phys_0"),
                bytes,
            )
        };
        let counters = Counters {
            engines: vec![
                // The game's two processes on the 3D engine, one also decoding video.
                engine(10, nvidia, 0, 30.0),
                engine(11, nvidia, 0, 20.0),
                engine(11, nvidia, 3, 40.0),
                // dwm, the kernel's, on both cards.
                engine(4, nvidia, 0, 5.0),
                engine(20, intel, 0, 7.0),
            ],
            process_dedicated: vec![
                memory(10, nvidia, 300),
                memory(11, nvidia, 200),
                memory(20, intel, 9),
            ],
            process_shared: vec![memory(10, nvidia, 50), memory(20, intel, 90)],
            adapter_dedicated: vec![
                (format!("luid_0x00000000_0x{nvidia:08X}_phys_0"), 900),
                (format!("luid_0x00000000_0x{intel:08X}_phys_0"), 20),
            ],
            adapter_shared: vec![(format!("luid_0x00000000_0x{intel:08X}_phys_0"), 150)],
        };
        let (game, dwm) = (
            GroupKey::from("exe:game.exe"),
            GroupKey::from("exe:dwm.exe"),
        );
        let groups = HashMap::from([(10, game.clone()), (11, game.clone()), (20, dwm.clone())]);
        let cards = cards(&adapters, &counters, &groups);

        let n = &cards[0];
        // 3D: 30 + 20 for the game, + 5 for the card; video decode 40.
        assert_eq!(n.busy_percent, 55.0);
        assert_eq!(n.dedicated_used, 900);
        assert_eq!(n.shared_used, None);
        assert_eq!(
            n.apps[&game],
            AppUse {
                busy_percent: 50.0,
                dedicated: 500,
                shared: 50,
            }
        );
        assert!(!n.apps.contains_key(&dwm));

        let i = &cards[1];
        assert_eq!(i.busy_percent, 7.0);
        assert_eq!(i.dedicated_used, 20);
        assert_eq!(i.shared_used, Some(150));
        assert_eq!(
            i.adapter.dedicated + i.adapter.shared,
            (128 << 20) + (8 << 30)
        );
        assert_eq!(
            i.apps[&dwm],
            AppUse {
                busy_percent: 7.0,
                dedicated: 9,
                shared: 90,
            }
        );
    }

    #[test]
    fn cleans_dxgi_adapter_descriptions() {
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0, 0]).collect() };
        assert_eq!(
            adapter_name_from_wide(&wide("NVIDIA GeForce RTX 4060 Laptop GPU")).as_deref(),
            Some("NVIDIA GeForce RTX 4060 Laptop GPU")
        );
        assert_eq!(
            adapter_name_from_wide(&wide("Intel(R) Iris(R) Xe Graphics")).as_deref(),
            Some("Intel Iris Xe Graphics")
        );
        assert_eq!(
            adapter_name_from_wide(&wide("AMD Radeon(TM) RX 7800 XT")).as_deref(),
            Some("AMD Radeon RX 7800 XT")
        );
        assert_eq!(adapter_name_from_wide(&wide("   ")), None);
    }
}
