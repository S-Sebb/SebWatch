//! The Linux reader on a recorded cgroup tree and /proc.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};

use sebwatch_core::linux::memory::{pressure, read, zswap};
use sebwatch_core::model::{CLOSED_APPS, GroupKey, Zswap};

/// Copies `from` into `to`, folder by folder.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// The `memory` fixture in `dir`, with the AppImage unit's dash escaped as systemd names it
/// (`\x2d`). Git keeps it without the backslash, which Windows can't check out.
fn escaped_fixture(dir: &Path) -> PathBuf {
    let fixtures = dir.join("memory");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/memory"),
        &fixtures,
    );
    let slice = fixtures.join("cgroup/user.slice/app.slice");
    std::fs::rename(
        slice.join("app-appimagekit_ab12cd34-x2dT3_Code@deadbeef.service"),
        slice.join(r"app-appimagekit_ab12cd34\x2dT3_Code@deadbeef.service"),
    )
    .unwrap();
    fixtures
}

#[test]
fn fixture_sums_exactly_to_mem_total() {
    let dir = tempfile::tempdir().unwrap();
    let fixtures = escaped_fixture(dir.path());
    let m = read(&fixtures.join("cgroup"), &fixtures.join("proc")).unwrap();

    let apps: Vec<_> = m
        .apps
        .iter()
        .map(|a| (a.name.as_str(), a.ram, a.file_cache, a.swap))
        .collect();
    // Discord's autostart service and its scope are one app; the AppImage is named by its main
    // process. Groups without processes count only what their children don't: Steam's exited
    // helper (cache 1500) and its slice's own cache (200) go to Steam, the only app in that
    // slice; the exited scope in the shared app.slice and the slices' own charges (cache 3000 in
    // app.slice, reclaimable slab 100 in user.slice) go to the closed-apps entry.
    assert_eq!(
        apps,
        [
            ("emulator-guide35", 11_500, 2_000, 5_000),
            ("t3code", 4_000, 0, 0),
            ("discord", 3_350, 450, 3_000),
            ("steam", 3_000, 1_700, 0),
            (CLOSED_APPS, 400, 3_800, 0),
        ]
    );
    assert!(m.apps[4].groups.is_empty());
    // The closed-apps entry keeps its groups, which sum to it; other apps keep none.
    let exited: Vec<_> = m.apps[4]
        .exited
        .iter()
        .map(|e| {
            let g = e.group.as_os_str().to_str().unwrap();
            (g, [e.ram, e.shmem, e.kernel, e.zswap, e.file_cache, e.swap])
        })
        .collect();
    // The exited scope's kernel 500 is 300 reclaimable slab, which the kernel frees on its own:
    // file cache, beside its 400 of page cache (file 600 less its shmem 200). Only its shmem
    // and the other 200 of kernel stay in RAM in use. user.slice's own charge is only
    // reclaimable slab: file cache, nothing in use.
    assert_eq!(
        exited,
        [
            (
                "user.slice/app.slice/app-gone-55.scope",
                [400, 200, 200, 0, 700, 0]
            ),
            ("user.slice", [0, 0, 0, 0, 100, 0]),
            ("user.slice/app.slice", [0, 0, 0, 0, 3_000, 0]),
        ]
    );
    assert!(m.apps[..4].iter().all(|a| a.exited.is_empty()));
    assert_eq!(m.apps[2].groups.len(), 2);
    // The emulator's processes sit in a child without the memory controller: charged to the
    // service, listed under the child (the key CPU and disk use).
    assert_eq!(
        m.apps[0].groups,
        [GroupKey::from(
            "user.slice/app.slice/emulator-guide35.service/qemu"
        )]
    );

    assert_eq!(m.total, 102_400);
    assert_eq!(m.free, 51_200);
    assert_eq!(m.available, 71_680);
    // Zswap is 2048 bytes; the apps hold 1200 of it in their RAM in use.
    assert_eq!(m.zswap_pool, 848);
    // File cache system-wide is Buffers 1 + Cached 9 - Shmem 2 + KReclaimable 1 KiB; the
    // apps' 7_950 of it is theirs, the rest no group is charged for.
    assert_eq!(m.system_caches, 9 * 1024 - 7_950);
    assert_eq!(m.kernel_caches, 1024);
    assert_eq!(
        m.kernel_and_drivers,
        102_400 - 51_200 - 30_200 - 848 - m.system_caches
    );
    let apps_sum: u64 = m.apps.iter().map(|a| a.ram + a.file_cache).sum();
    assert_eq!(
        apps_sum + m.free + m.zswap_pool + m.system_caches + m.kernel_and_drivers,
        m.total
    );
    let proc = fixtures.join("proc");
    assert_eq!(pressure(&proc), Some(1.92));
    // zswap holds pages here though no sysfs says it is on.
    let (stored, pool) = (10 * 1024, 2 * 1024);
    assert_eq!(zswap(&proc, &fixtures), Some(Zswap { stored, pool }));
    // A kernel without pressure tracking or zswap.
    assert_eq!(pressure(&fixtures), None);
    assert_eq!(zswap(&fixtures, &fixtures), None);
}

#[test]
fn parts_that_claim_more_than_mem_total_take_it_off_free_then_file_cache() {
    // MemFree and the charges are read moments apart (#147). The apps hold 26_050 of RAM in use
    // and the closed-apps entry's cache, zswap 848 and running apps' file cache 4_150.
    let over = |total_kb: u64, free_kb: u64| {
        let dir = tempfile::tempdir().unwrap();
        let fixtures = escaped_fixture(dir.path());
        let meminfo = fixtures.join("proc/meminfo");
        let text = std::fs::read_to_string(&meminfo)
            .unwrap()
            .replace(
                "MemTotal:            100 kB",
                &format!("MemTotal: {total_kb} kB"),
            )
            .replace(
                "MemFree:              50 kB",
                &format!("MemFree: {free_kb} kB"),
            );
        std::fs::write(&meminfo, text).unwrap();
        let m = read(&fixtures.join("cgroup"), &fixtures.join("proc")).unwrap();
        let apps: u64 = m.apps.iter().map(|a| a.ram + a.file_cache).sum();
        let parts = apps + m.free + m.zswap_pool + m.system_caches + m.kernel_and_drivers;
        assert_eq!((m.kernel_and_drivers, m.system_caches), (0, 0));
        let caches: Vec<u64> = m.apps.iter().map(|a| a.file_cache).collect();
        (parts, m.free, caches, m.kernel_caches)
    };
    // Free covers the excess; KReclaimable is still named.
    let excess = 80 * 1024 + 26_050 + 848 + 4_150 - 102_400;
    assert_eq!(
        over(100, 80),
        (
            102_400,
            80 * 1024 - excess,
            vec![2_000, 0, 450, 1_700, 3_800],
            1024
        )
    );
    // It doesn't: the rest comes off the biggest file cache; the closed apps keep theirs. Which
    // cache survived is unknown, so no kernel caches are named.
    let excess = 10 * 1024 + 26_050 + 848 + 4_150 - 30 * 1024;
    let cut = excess - 10 * 1024;
    assert_eq!(
        over(30, 10),
        (30 * 1024, 0, vec![2_000 - cut, 0, 450, 1_700, 3_800], 0)
    );
    // RAM in use and zswap alone claim more than MemTotal: nothing left to cut, so the parts
    // stay over it and the bar scales them to fit.
    assert_eq!(over(20, 10), (26_050 + 848, 0, vec![0, 0, 0, 0, 3_800], 0));
}

#[test]
fn reclaimable_slab_is_file_cache_without_a_kernel_total() {
    // Linux 5.15's memory.stat lists slab_reclaimable but no kernel total.
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/memory-5.15");
    let m = read(&fixtures.join("cgroup"), &fixtures.join("proc")).unwrap();
    // RAM in use as before (anon + shmem: no kernel total to count); file cache gains the
    // reclaimable slab.
    let app = &m.apps[0];
    assert_eq!((app.ram, app.file_cache), (5_120, 7_168 + 2_048));
    assert_eq!(m.kernel_caches, 2_048);
}

#[test]
fn reclaimable_slab_is_capped_per_group_and_the_rest_is_file_cache_too() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/memory-slab");
    let m = read(&fixtures.join("cgroup"), &fixtures.join("proc")).unwrap();
    // The scope reports more reclaimable slab (150 KiB) than kernel memory (100 KiB): capped at
    // 100 KiB both where it shows and where its exited slice subtracts it, so the slice's own
    // share is 200 KiB of kernel, 100 KiB of it reclaimable.
    let app = &m.apps[0];
    assert_eq!((app.ram, app.file_cache), (100 * 1024, 200 * 1024));
    // SReclaimable is 1200 KiB, 200 KiB of it charged to the app: the other 1000 KiB is file
    // cache too, not kernel.
    // No KReclaimable (before Linux 4.20): SReclaimable stands in.
    assert_eq!(m.system_caches, 1000 * 1024);
    assert_eq!(m.kernel_caches, 1200 * 1024);
    assert_eq!(m.kernel_and_drivers, (10_000 - 1_000 - 300 - 1_000) * 1024);
}

#[test]
fn page_cache_and_reclaimable_kernel_memory_no_group_is_charged_for_are_file_cache() {
    // #166: the root group's page cache and reclaimable kernel memory outside the slab are
    // freed on their own like the apps' file cache: File cache, not Kernel, drivers and
    // unattributed.
    let read_with = |cached_kb: u64, k_reclaimable_kb: u64| {
        let dir = tempfile::tempdir().unwrap();
        let fixtures = escaped_fixture(dir.path());
        let meminfo = fixtures.join("proc/meminfo");
        let text = std::fs::read_to_string(&meminfo)
            .unwrap()
            .replace(
                "Cached:                9 kB",
                &format!("Cached: {cached_kb} kB"),
            )
            .replace(
                "KReclaimable:          1 kB",
                &format!("KReclaimable: {k_reclaimable_kb} kB"),
            );
        std::fs::write(&meminfo, text).unwrap();
        let m = read(&fixtures.join("cgroup"), &fixtures.join("proc")).unwrap();
        let apps: u64 = m.apps.iter().map(|a| a.ram + a.file_cache).sum();
        let parts = apps + m.free + m.zswap_pool + m.system_caches + m.kernel_and_drivers;
        assert_eq!(parts, m.total);
        (m.system_caches, m.kernel_and_drivers, m.kernel_caches)
    };
    let (caches, kernel, _) = read_with(9, 1);
    // 4 KiB more page cache in the root group, and 2 KiB of reclaimable kernel memory outside
    // the slab: both move from Kernel to File cache.
    assert_eq!(read_with(13, 1), (caches + 4096, kernel - 4096, 1024));
    assert_eq!(read_with(9, 3), (caches + 2048, kernel - 2048, 3 * 1024));
    // More than the remainder: File cache takes all of it, Kernel stops at 0.
    let (caches, kernel, _) = read_with(100, 1);
    assert_eq!((kernel, caches), (0, 102_400 - 51_200 - 30_200 - 848));
    // The apps' file cache (7_950), read moments apart, exceeds the system-wide figure (Cached
    // 4 + Buffers 1 - Shmem 2 + KReclaimable 1 KiB): they keep theirs, nothing more is added,
    // and the kernel caches named are at most theirs.
    let (caches, kernel, kernel_caches) = read_with(4, 1);
    assert_eq!((caches, kernel), (0, 102_400 - 51_200 - 30_200 - 848));
    assert!(kernel_caches <= 7_950);
}

#[test]
fn splits_by_app_needs_the_memory_controller_and_a_user_session() {
    use sebwatch_core::linux::memory::splits_by_app;
    let root = std::env::temp_dir().join(format!("sebwatch-split-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let session = root.join("user.slice/user-1000.slice/user@1000.service/app.slice");
    std::fs::create_dir_all(&session).unwrap();
    let controls = root.join("cgroup.subtree_control");

    std::fs::write(&controls, "cpu io memory pids\n").unwrap();
    assert!(splits_by_app(&root));
    // No memory accounting below the root (or no cgroup v2 at all).
    std::fs::write(&controls, "cpu io pids\n").unwrap();
    assert!(!splits_by_app(&root));
    std::fs::remove_file(&controls).unwrap();
    assert!(!splits_by_app(&root));
    // No systemd user session: no per-app groups.
    std::fs::write(&controls, "memory\n").unwrap();
    std::fs::remove_dir_all(root.join("user.slice/user-1000.slice")).unwrap();
    assert!(!splits_by_app(&root));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn totals_come_from_meminfo_and_errors_name_the_file() {
    use sebwatch_core::linux::memory::totals;
    let dir = std::env::temp_dir().join(format!("sebwatch-totals-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("meminfo"),
        "MemTotal: 100 kB\nMemFree: 10 kB\nBuffers: 2 kB\nCached: 30 kB\nShmem: 7 kB\nSReclaimable: 3 kB\nKReclaimable: 4 kB\nZswap: 1 kB\n",
    )
    .unwrap();
    let t = totals(&dir).unwrap();
    assert_eq!(
        (t.total, t.free, t.file_cache, t.kernel_caches, t.zswap_pool),
        (100 * 1024, 10 * 1024, 29 * 1024, 4 * 1024, 1024)
    );
    std::fs::remove_file(dir.join("meminfo")).unwrap();
    let error = read(&dir, &dir).unwrap_err().to_string();
    assert!(
        error.starts_with("cannot read ") && error.contains("meminfo"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
