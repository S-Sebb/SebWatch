//! CPU and disk counters per cgroup, from `cpu.stat` and `io.stat`; [`crate::accounting::rates`]
//! turns two reads one refresh apart into rates.

use std::fs;
use std::path::Path;

use crate::model::{CpuIo, CpuIoSample, GroupKey};

/// Reads the counters of `groups`, cgroups under `root` (the groups with processes, see
/// [`super::cgroup::walk`]; the app passes those of the memory reading, so the
/// hierarchy is walked once per refresh). A group that vanishes mid-read is left out.
pub fn read_sample<'a>(root: &Path, groups: impl IntoIterator<Item = &'a GroupKey>) -> CpuIoSample {
    let mut sample = CpuIoSample::new();
    for group in groups {
        let dir = root.join(group.as_os_str());
        let Some(usage_usec) = fs::read_to_string(dir.join("cpu.stat"))
            .ok()
            .and_then(|s| parse_usage_usec(&s))
        else {
            continue;
        };
        // io.stat is absent when the io controller isn't enabled for this subtree: no disk numbers.
        let io = fs::read_to_string(dir.join("io.stat"))
            .ok()
            .map(|s| parse_io_stat(&s));
        sample.insert(group.clone(), CpuIo { usage_usec, io });
    }
    sample
}

fn parse_usage_usec(cpu_stat: &str) -> Option<u64> {
    cpu_stat
        .lines()
        .find_map(|line| line.strip_prefix("usage_usec ")?.trim().parse().ok())
}

/// Sums `rbytes` and `wbytes` over all devices (one line per device: `8:0 rbytes=.. wbytes=..`).
fn parse_io_stat(io_stat: &str) -> (u64, u64) {
    let (mut read, mut write) = (0, 0);
    for field in io_stat.split_whitespace() {
        if let Some(v) = field.strip_prefix("rbytes=") {
            read += v.parse::<u64>().unwrap_or(0);
        } else if let Some(v) = field.strip_prefix("wbytes=") {
            write += v.parse::<u64>().unwrap_or(0);
        }
    }
    (read, write)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::accounting::rates;
    use crate::linux::cgroup::walk;
    use crate::model::Rates;

    fn keys(root: &Path) -> Vec<GroupKey> {
        walk(root)
            .unwrap()
            .with_processes
            .iter()
            .map(|g| crate::linux::key(g))
            .collect()
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("sebwatch-cpu-io-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Fixture(dir)
        }

        fn group(&self, rel: &str, procs: &str, usage_usec: u64, io_stat: Option<&str>) {
            let dir = self.0.join(rel);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("cgroup.procs"), procs).unwrap();
            fs::write(
                dir.join("cpu.stat"),
                format!("usage_usec {usage_usec}\nuser_usec 0\nsystem_usec 0\n"),
            )
            .unwrap();
            match io_stat {
                Some(s) => fs::write(dir.join("io.stat"), s).unwrap(),
                None => drop(fs::remove_file(dir.join("io.stat"))),
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rates_between_two_reads() {
        let fx = Fixture::new("rates");
        // Root counters are system-wide and must not appear.
        fs::write(fx.0.join("cgroup.procs"), "2\n").unwrap();
        fs::write(fx.0.join("cpu.stat"), "usage_usec 999999999\n").unwrap();
        // A parent slice without processes of its own is not a leaf.
        fx.group("user.slice", "", 0, None);
        let app = "user.slice/app-firefox-1.scope";
        fx.group(
            app,
            "100\n101\n",
            1_000_000,
            Some("8:0 rbytes=1000 wbytes=0 rios=1 wios=0\n259:0 rbytes=0 wbytes=500\n"),
        );
        fx.group("system.slice/old.service", "200\n", 5_000_000, None);
        let first = read_sample(&fx.0, &keys(&fx.0));

        fx.group(
            app,
            "100\n101\n",
            4_000_000,
            Some("8:0 rbytes=3000 wbytes=0 rios=2 wios=0\n259:0 rbytes=0 wbytes=4500\n"),
        );
        // One group vanishes between reads, one appears with a large lifetime total.
        fs::remove_dir_all(fx.0.join("system.slice/old.service")).unwrap();
        fx.group(
            "system.slice/new.service",
            "300\n",
            50_000_000,
            Some("8:0 rbytes=1000000 wbytes=1000000\n"),
        );
        let second = read_sample(&fx.0, &keys(&fx.0));

        let r = rates(&first, &second, Duration::from_secs(2));
        let keys: Vec<_> = r.keys().map(|k| k.as_os_str().to_str().unwrap()).collect();
        assert_eq!(keys, ["system.slice/new.service", app]);
        assert_eq!(
            r[&GroupKey::from(app)],
            Rates {
                cpu_cores: 1.5,
                io: Some((1000.0, 2000.0)),
            }
        );
        let new = Rates {
            cpu_cores: 0.0,
            io: Some((0.0, 0.0)),
        };
        assert_eq!(r[&GroupKey::from("system.slice/new.service")], new);
    }

    #[test]
    fn groups_whose_names_show_alike_keep_their_own_counters() {
        use std::os::unix::ffi::OsStrExt;
        let fx = Fixture::new("alike");
        fx.group("app-\u{fffd}.scope", "1\n", 1_000, None);
        let raw = std::ffi::OsStr::from_bytes(b"app-\xff.scope");
        fs::create_dir_all(fx.0.join(raw)).unwrap();
        fs::write(fx.0.join(raw).join("cgroup.procs"), "2\n").unwrap();
        fs::write(fx.0.join(raw).join("cpu.stat"), "usage_usec 2000\n").unwrap();
        let sample = read_sample(&fx.0, &keys(&fx.0));
        assert_eq!(sample[&GroupKey::new(raw)].usage_usec, 2_000);
        assert_eq!(
            sample[&GroupKey::from("app-\u{fffd}.scope")].usage_usec,
            1_000
        );
    }

    #[test]
    fn a_group_without_io_stat_has_no_disk_figures() {
        let fx = Fixture::new("no-io");
        fx.group("system.slice/a.service", "1\n", 1_000_000, None);
        let groups = keys(&fx.0);
        let first = read_sample(&fx.0, &groups);
        fx.group("system.slice/a.service", "1\n", 3_000_000, None);
        let second = read_sample(&fx.0, &groups);
        let r = rates(&first, &second, Duration::from_secs(2));
        assert_eq!(r[&GroupKey::from("system.slice/a.service")].io, None);
    }

    #[test]
    fn reused_path_with_lower_counters_shows_zero() {
        let path = GroupKey::from("app.scope");
        let prev = CpuIoSample::from([(
            path.clone(),
            CpuIo {
                usage_usec: 9_000_000,
                io: Some((500, 500)),
            },
        )]);
        let cur = CpuIoSample::from([(
            path.clone(),
            CpuIo {
                usage_usec: 1_000,
                io: Some((0, 0)),
            },
        )]);
        assert_eq!(
            rates(&prev, &cur, Duration::from_secs(1))[&path],
            Rates {
                cpu_cores: 0.0,
                io: Some((0.0, 0.0)),
            }
        );
    }
}
