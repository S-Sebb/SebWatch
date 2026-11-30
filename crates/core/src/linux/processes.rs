//! The processes inside one app, read only while its row is expanded: [`read_sample`] reads every
//! process of the app's groups from procfs; [`crate::accounting::drill_down`] turns two samples
//! one refresh apart into rows. A process's RAM is `Pss_Anon + Pss_Shmem` of `smaps_rollup`, its
//! swap `SwapPss`, its CPU `utime + stime` of `stat`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::model::{GroupKey, Process, ProcessRow, ProcessSample};

/// `USER_HZ`, the unit of `utime`/`stime` in `/proc/<pid>/stat`: 100 on every architecture
/// Linux desktops run on, fixed by the ABI.
const TICKS_PER_SEC: u64 = 100;

/// Reads every process in `groups` (relative to `cgroup_root`) from `proc_root`. A group or
/// process that is gone mid-read is left out. A process already in `prev` (the same PID, start
/// and `comm`) keeps its name, user and command line from there: reading `cmdline` and `status`
/// again would add a fifth to each refresh (#71). A changed `comm` (an `exec`, which keeps the
/// PID and start) reads them afresh.
pub fn read_sample(
    cgroup_root: &Path,
    proc_root: &Path,
    groups: &[GroupKey],
    prev: &ProcessSample,
) -> ProcessSample {
    let known: HashMap<(u32, u64), &Process> = prev
        .values()
        .flatten()
        .map(|p| ((p.pid, p.start), p))
        .collect();
    let mut sample = ProcessSample::new();
    for group in groups {
        let Ok(procs) =
            fs::read_to_string(cgroup_root.join(group.as_os_str()).join("cgroup.procs"))
        else {
            continue;
        };
        let processes = procs
            .lines()
            .filter_map(|pid| read_process(&proc_root.join(pid), pid.parse().ok()?, &known))
            .collect();
        sample.insert(group.clone(), processes);
    }
    sample
}

fn read_process(dir: &Path, pid: u32, known: &HashMap<(u32, u64), &Process>) -> Option<Process> {
    let stat = fs::read_to_string(dir.join("stat")).ok()?;
    // `pid (comm) state ...`: comm may hold spaces and parentheses, so split at the last `)`.
    let (head, rest) = stat.rsplit_once(')')?;
    let comm = head.split_once('(')?.1;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // Fields after comm start at field 3 (state): utime is 14, stime 15, starttime 22.
    let field = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
    let (cpu_ticks, start_time) = (field(14)? + field(15)?, field(22)?);

    let (ram, swap, unreadable) = match fs::read_to_string(dir.join("smaps_rollup")) {
        Ok(rollup) => {
            let kb = |key: &str| {
                rollup
                    .lines()
                    .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
                    .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                    .unwrap_or(0)
                    * 1024
            };
            (
                Some(kb("Pss_Anon") + kb("Pss_Shmem")),
                Some(kb("SwapPss")),
                None,
            )
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None, // exited mid-read
        Err(e) => (None, None, Some(e.kind())),
    };
    let (name, args, uid) = match known.get(&(pid, start_time)) {
        Some(p) if p.short_name == comm => (p.name.clone(), p.args.clone(), p.owner),
        _ => {
            let cmdline = fs::read(dir.join("cmdline")).ok();
            let uid = fs::read_to_string(dir.join("status"))
                .ok()
                .and_then(|status| real_uid(&status));
            (
                complete_name(dir, comm, cmdline.as_deref()),
                cmdline.as_deref().map(arguments).unwrap_or_default(),
                uid,
            )
        }
    };
    Some(Process {
        pid,
        name,
        ram,
        swap,
        unreadable,
        args,
        owner: uid,
        short_name: comm.to_owned(),
        cpu_time: Duration::from_millis(cpu_ticks * 1000 / TICKS_PER_SEC),
        start: start_time,
    })
}

/// `/proc/<pid>/cmdline`'s NUL-separated arguments, empty ones left out.
fn arguments(cmdline: &[u8]) -> Vec<String> {
    cmdline
        .split(|&b| b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

/// The real user ID: the first of the four on `status`'s `Uid:` line.
fn real_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// When the system booted, in seconds since the Unix epoch: `btime` in `/proc/stat`. A process's
/// start (`starttime` in ticks) counts from it.
pub fn boot_time(proc_root: &Path) -> Option<u64> {
    fs::read_to_string(proc_root.join("stat"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()
}

/// A process's start in seconds since the Unix epoch, from [`boot_time`].
pub fn started_at(boot_time: u64, p: &ProcessRow) -> u64 {
    boot_time + p.start / TICKS_PER_SEC
}

/// `comm` is the kernel's process name cut to 15 bytes. A name that long may be cut, so it is
/// completed from the base name of `argv[0]` (`cmdline`), else of `exe`, when that starts with
/// it (a process can rewrite its `argv[0]`). `dir` is the process's procfs directory.
pub fn full_name(dir: &Path, comm: &str) -> String {
    if comm.len() < COMM_LEN {
        return comm.to_owned();
    }
    complete_name(dir, comm, fs::read(dir.join("cmdline")).ok().as_deref())
}

const COMM_LEN: usize = 15;

/// [`full_name`] with `cmdline` already read.
fn complete_name(dir: &Path, comm: &str, cmdline: Option<&[u8]>) -> String {
    if comm.len() < COMM_LEN {
        return comm.to_owned();
    }
    let argv0 = cmdline.and_then(|cmdline| {
        let argv0 = cmdline.split(|&b| b == 0).next()?;
        Some(String::from_utf8_lossy(argv0).into_owned())
    });
    let exe = || {
        Some(
            fs::read_link(dir.join("exe"))
                .ok()?
                .to_string_lossy()
                .into_owned(),
        )
    };
    argv0
        .into_iter()
        .chain(std::iter::once_with(exe).flatten())
        .map(|path| path.rsplit('/').next().unwrap_or_default().to_owned())
        .find(|name| name.len() > COMM_LEN && name.starts_with(comm))
        .unwrap_or_else(|| comm.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::accounting::drill_down;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("sebwatch-processes-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Fixture(dir)
        }

        fn group(&self, rel: &str, pids: &[u32]) {
            let dir = self.0.join("cgroup").join(rel);
            fs::create_dir_all(&dir).unwrap();
            let procs: String = pids.iter().map(|p| format!("{p}\n")).collect();
            fs::write(dir.join("cgroup.procs"), procs).unwrap();
        }

        /// `rollup` = Some((Pss_Anon, Pss_Shmem, SwapPss)) in kB; None = unreadable.
        fn process(
            &self,
            pid: u32,
            comm: &str,
            ticks: u64,
            start: u64,
            rollup: Option<(u64, u64, u64)>,
        ) {
            let dir = self.0.join("proc").join(pid.to_string());
            fs::create_dir_all(&dir).unwrap();
            // Fields 3..=22; utime (14) carries all the ticks, stime (15) is 0.
            let mut fields = vec!["0"; 20];
            let (ticks, start) = (ticks.to_string(), start.to_string());
            fields[14 - 3] = &ticks;
            fields[22 - 3] = &start;
            fs::write(
                dir.join("stat"),
                format!("{pid} ({comm}) {}\n", fields.join(" ")),
            )
            .unwrap();
            let rollup_path = dir.join("smaps_rollup");
            match rollup {
                Some((anon, shmem, swap)) => fs::write(
                    rollup_path,
                    format!(
                        "Rss: 9999 kB\nPss: 9999 kB\nPss_Anon: {anon} kB\nPss_File: 777 kB\n\
                         Pss_Shmem: {shmem} kB\nSwap: 9999 kB\nSwapPss: {swap} kB\n"
                    ),
                )
                .unwrap(),
                // A directory where the file should be: reading fails with an error other than
                // NotFound, as for another user's process.
                None => fs::create_dir_all(rollup_path).unwrap(),
            }
        }

        fn path(&self, pid: u32, file: &str) -> PathBuf {
            self.0.join("proc").join(pid.to_string()).join(file)
        }

        fn exit(&self, pid: u32) {
            fs::remove_dir_all(self.0.join("proc").join(pid.to_string())).unwrap();
        }

        fn sample(&self, groups: &[GroupKey]) -> ProcessSample {
            self.sample_after(groups, &ProcessSample::new())
        }

        fn sample_after(&self, groups: &[GroupKey], prev: &ProcessSample) -> ProcessSample {
            read_sample(&self.0.join("cgroup"), &self.0.join("proc"), groups, prev)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rows_sum_to_app_ram_across_groups_and_exits() {
        let fx = Fixture::new("sum");
        let (agent_a, agent_b) = (
            GroupKey::from("user.slice/app-claude-1.scope"),
            GroupKey::from("user.slice/app-claude-2.scope"),
        );
        let groups = [
            agent_a.clone(),
            agent_b.clone(),
            GroupKey::from("gone.scope"),
        ];
        fx.group("user.slice/app-claude-1.scope", &[100, 101, 102]);
        fx.group("user.slice/app-claude-2.scope", &[200]);
        fx.process(100, "claude (main)", 1_000, 5, Some((40, 10, 3)));
        fx.process(101, "cargo", 500, 6, Some((20, 0, 0)));
        fx.process(102, "rustc", 0, 7, Some((5, 0, 0)));
        fx.process(200, "root-helper", 300, 8, None);
        let first = fx.sample(&groups);

        // Between reads: 101 exits but still sits in cgroup.procs (exits mid-read), 102's PID
        // is reused by a new process with a later start, 103 starts, the others run on.
        fx.exit(101);
        fx.process(102, "node", 900, 50, Some((30, 0, 1)));
        fx.group("user.slice/app-claude-1.scope", &[100, 101, 102, 103]);
        fx.process(103, "bash", 40, 60, Some((2, 0, 0)));
        fx.process(100, "claude (main)", 1_150, 5, Some((50, 10, 3)));
        fx.process(200, "root-helper", 400, 8, None);
        let second = fx.sample(&groups);

        let app_ram = 200 * 1024;
        let d = drill_down(app_ram, &first, &second, Duration::from_secs(2));

        let rows: Vec<_> = d.groups[0]
            .processes
            .iter()
            .map(|p| (p.pid, p.name.as_str(), p.ram, p.swap, p.cpu_cores))
            .collect();
        assert_eq!(d.groups[0].group, agent_a);
        assert_eq!(
            rows,
            [
                (100, "claude (main)", Some(60 * 1024), Some(3 * 1024), 0.75),
                (102, "node", Some(30 * 1024), Some(1024), 0.0),
                (103, "bash", Some(2 * 1024), Some(0), 0.0),
            ]
        );
        assert_eq!((d.groups[0].ram, d.groups[0].swap), (92 * 1024, 4 * 1024));
        // The other user's process is listed with its CPU but no memory.
        assert_eq!(d.groups[1].group, agent_b);
        assert_eq!(d.groups[1].processes[0].ram, None);
        assert!(d.groups[1].processes[0].unreadable.is_some());
        assert_eq!(d.groups[0].processes[0].unreadable, None);
        assert_eq!(d.groups[1].cpu_cores, 0.5);
        assert_eq!(d.groups.len(), 2);

        let rows_ram: u64 = d.groups.iter().map(|g| g.ram).sum();
        assert_eq!(rows_ram + d.not_attributed, app_ram);
        assert_eq!(d.not_attributed, 108 * 1024);
        assert_eq!(d.over_charge, 0);
    }

    #[test]
    fn first_read_shows_no_cpu() {
        let fx = Fixture::new("first");
        let group = GroupKey::from("app.scope");
        fx.group("app.scope", &[1]);
        fx.process(1, "app", 10_000, 1, Some((1, 0, 0)));
        let cur = fx.sample(std::slice::from_ref(&group));
        let d = drill_down(0, &ProcessSample::new(), &cur, Duration::from_secs(1));
        assert_eq!(d.groups[0].cpu_cores, 0.0);
        // Processes over the app's charge (pages shared across apps): no remainder, no
        // underflow, and the excess is reported.
        assert_eq!((d.not_attributed, d.over_charge), (0, 1024));
    }

    #[test]
    fn cut_names_are_completed_from_cmdline_or_exe() {
        let fx = Fixture::new("names");
        let group = GroupKey::from("app.scope");
        fx.group("app.scope", &[1, 2, 3, 4, 5]);
        for (pid, comm) in [
            (1, "xdg-desktop-por"),
            (2, "gnome-calendar-"),
            (3, "Isolated Web Co"),
            (4, "kded6"),
            (5, "unreadable-name"),
        ] {
            fx.process(pid, comm, 0, 1, Some((1, 0, 0)));
        }
        let proc = |pid, file| fx.path(pid, file);
        fs::write(
            proc(1, "cmdline"),
            "/usr/libexec/xdg-desktop-portal\0--verbose\0",
        )
        .unwrap();
        // Empty cmdline (a zombie): the exe link.
        fs::write(proc(2, "cmdline"), "").unwrap();
        std::os::unix::fs::symlink("/usr/libexec/gnome-calendar-server", proc(2, "exe")).unwrap();
        // A rewritten argv[0] that isn't the program: the short name stays.
        fs::write(
            proc(3, "cmdline"),
            "/usr/lib/firefox/firefox -contentproc\0",
        )
        .unwrap();
        // Short names never read cmdline.
        fs::write(proc(4, "cmdline"), "/usr/bin/kded6-not-this\0").unwrap();

        let sample = fx.sample(std::slice::from_ref(&group));
        let names: Vec<_> = sample[&group].iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "xdg-desktop-portal",
                "gnome-calendar-server",
                "Isolated Web Co",
                "kded6",
                "unreadable-name"
            ]
        );
    }

    #[test]
    fn command_line_user_and_start() {
        let fx = Fixture::new("details");
        let group = GroupKey::from("app.scope");
        fx.group("app.scope", &[1, 2]);
        fx.process(1, "python3", 0, 12_345, Some((1, 0, 0)));
        fx.process(2, "kworker/0:1", 0, 7, Some((1, 0, 0)));
        fs::write(fx.path(1, "cmdline"), "python3\0-m\0http.server\0\08372\0").unwrap();
        fs::write(
            fx.path(1, "status"),
            "Name:\tpython3\nUmask:\t0022\nUid:\t1000\t0\t0\t0\nGid:\t1000\t1000\t1000\t1000\n",
        )
        .unwrap();
        // A kernel thread: an empty cmdline and, here, no status.
        fs::write(fx.path(2, "cmdline"), "").unwrap();

        let sample = fx.sample(std::slice::from_ref(&group));
        let p = &drill_down(0, &ProcessSample::new(), &sample, Duration::ZERO).groups[0].processes;
        // An empty argument is left out, not shown as a double space.
        assert_eq!(p[0].args, ["python3", "-m", "http.server", "8372"]);
        assert_eq!(p[0].owner, Some(1000));
        assert_eq!((p[1].args.len(), p[1].owner), (0, None));

        fs::write(
            fx.0.join("proc").join("stat"),
            "cpu  1 2 3\nintr 9\nbtime 1764000000\nprocesses 5\n",
        )
        .unwrap();
        let boot = boot_time(&fx.0.join("proc")).unwrap();
        // 12 345 ticks of 1/100 s after boot.
        assert_eq!(started_at(boot, &p[0]), 1_764_000_123);

        // The next refresh keeps what it read of a process it has seen: not its rewritten
        // command line. A new process with the same PID is read afresh.
        fs::write(fx.path(1, "cmdline"), "python3\0-c\0pass\0").unwrap();
        let again = fx.sample_after(std::slice::from_ref(&group), &sample);
        assert_eq!(
            again[&group][0].args,
            ["python3", "-m", "http.server", "8372"]
        );
        fx.process(1, "python3", 0, 99_999, Some((1, 0, 0)));
        let reused = fx.sample_after(std::slice::from_ref(&group), &sample);
        assert_eq!(reused[&group][0].args, ["python3", "-c", "pass"]);
        // An exec keeps the PID and start but changes `comm`: read afresh, user too.
        fx.process(1, "bash", 0, 12_345, Some((1, 0, 0)));
        fs::write(fx.path(1, "cmdline"), "bash\0run.sh\0").unwrap();
        let bash = fx.sample_after(std::slice::from_ref(&group), &sample);
        fx.process(1, "python3", 0, 12_345, Some((1, 0, 0)));
        fs::write(fx.path(1, "cmdline"), "python3\0train.py\0").unwrap();
        fs::write(fx.path(1, "status"), "Uid:\t1001\t1001\t1001\t1001\n").unwrap();
        let exec = &fx.sample_after(std::slice::from_ref(&group), &bash)[&group][0];
        assert_eq!((exec.name.as_str(), exec.owner), ("python3", Some(1001)));
        assert_eq!(exec.args, ["python3", "train.py"]);
    }
}
