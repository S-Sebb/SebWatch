# How usage is accounted

The method was checked against a live system (15.3 GB laptop, 2026-11-15): the per-app sums
plus the system rows below matched `MemTotal` to within the kernel's untracked allocations.

## Apps are cgroups

On a systemd desktop every launched app runs in its own cgroup v2 group: a scope
(`app-<launcher>-<desktop id>-<random>.scope`, `app-flatpak-<app id>-<n>.scope`) or a service
(`app-steam@autostart.service`, `emulator-guide35.service`). Child processes stay in their
parent's group, so a build an agent starts is charged to that agent.

- **Leaves**: walk `/sys/fs/cgroup` once (`crates/core/src/linux/cgroup.rs`, shared by memory, CPU
  and disk) and keep every group whose `cgroup.procs` is non-empty, skipping the root (its
  counters are system-wide; its own processes are kernel threads). Memory is read from the
  nearest of these groups or their ancestors that has `memory.stat` (a child without the memory
  controller, such as `systemd-udevd.service/udev`, is charged to its parent), each such group
  once.
- **Groups without processes**: the same walk lists them. Linux keeps charging a group for
  memory its exited processes left behind (mostly page cache, also tmpfs files and kernel
  objects), and removing a group moves its charges to its parent, so slices hold some too.
  Each such group with `memory.stat` counts only its own share: its `memory.stat` (and
  `memory.swap.current`) minus its memory children's, field by field, floored at 0 (parent and
  children are read moments apart). That share goes to the running app whose groups are the
  only ones in the nearest enclosing group that has any (a Steam slice with an exited helper
  scope: Steam), otherwise to one entry, **Left by closed apps** (`model::CLOSED_APPS`), with
  no groups of processes; its `exited` lists each group it holds with that group's own share
  (they sum to the entry), and of each share's RAM in use its `shmem`, its unreclaimable
  kernel memory and its `zswap`. A group without processes holds no `anon` of its own, but a
  process that moved to another group leaves the memory it had allocated charged here: that
  is RAM in use minus the other three. The window names them as it names apps (`naming.rs`),
  merging groups of one name.
- **Grouping**: several groups can belong to one app (each Claude agent gets its own scope,
  T3 Code has an AppImage service and a scope). Group them by `naming::clean_name`: strip the
  `.scope/.service/.slice` suffix, the template instance (`@autostart`, `@<id>`), the `app-`,
  `flatpak-` and `dbus-:<bus>-` prefixes and the random tail (a number or a hex id of 8+
  digits), and unescape `\x2d`. Generated names that say nothing (`appimagekit_<hash>`)
  fall back to the most common process name in the group.
- **Display name and icon** (`crates/core/src/linux/naming.rs`): a group whose main process is
  `qemu-system*` is "Android emulator · <instance>" (its Description is a long shell command);
  a Steam game's scope (`app-steam-app<AppId>-<pid>.scope`, whose main process is Steam's
  `reaper`) is named by the game's Steam shortcut (the `.desktop` file whose `Exec` runs
  `steam://rungameid/<AppId>`), else by the `name` in its `appmanifest_<AppId>.acf` in any library
  listed in `libraryfolders.vdf` (native or Flatpak Steam), with icon `steam_icon_<AppId>`;
  else the matching `.desktop` file's `Name`/`Icon` (desktop id or Flatpak id, searched in the
  XDG data dirs and Flatpak exports), else the unit file's `Description=` (read from disk, also
  from the `foo@.service` template), else the cleaned name. A `systemd-run` unit's Description
  is its command line (`[systemd-run] /home/…/claude-t3 --output-format …`), so it is named by
  the program it runs instead: the full name of its main process (the command may be a wrapper
  script), else the command's first word after `setsid`/`env`/`nohup`, as a cleaned base name.
  T3 Code runs each coding agent as such a unit inside `app-t3code-agents-<id>.slice`; those
  are "<Program> agents" (`Claude agents`; the program capitalised, or its product spelling from a
  small table in `naming.rs`, such as `OpenCode`) with the terminal icon, and the row's detail counts
  its groups as agents ("13 agents") rather than "groups". Without a desktop file the icon is
  the generic `application-x-executable`, which the window draws as its own gear icon
  (`crates/app/icons/generic-app.svg`). Results are cached per leaf name.

## Apps on Windows (`crates/core/src/windows/`)

Windows has no cgroups, so apps are built from the process table. `ntprocess.rs` reads every
process of every session in one `NtQuerySystemInformation(SystemProcessInformation)` call, with
no handle or privilege (about 0.5–5 ms for 100–220 processes), and parses the x64
`SYSTEM_PROCESS_INFORMATION` buffer from bytes, so a table recorded on `windows-latest`
(`tests/fixtures/windows/process-table.bin`, made by the `windows_apps` example with
`--record`) tests it on Linux. Image paths come from class 88 (`SystemProcessIdInformation`),
which answers for processes a plain user can't open, as NT paths (`\Device\HarddiskVolume3\…`)
mapped to drive letters through `QueryDosDeviceW`; they and the Store package are read once per
process, cached by PID and `CreateTime`.

`apps.rs` gives each process a group key, the first rule that matches:

1. it runs services (`EnumServicesStatusExW`): `svc:<service name>`, the first by name;
2. it belongs to a Store package (`GetPackageFamilyName`): `pkg:<package family>`;
3. its parent's group, so a browser's renderers join the browser and a build started in an
   app's terminal counts under that app. A parent created after the child is another process
   under a reused PID and doesn't count. Nor does one that has exited: it stays listed while
   anyone holds a handle to it, so for each listed process without threads SebWatch opens it,
   checks its creation time and waits on it for 0 ms, and skips it only when that wait says it
   has exited (one it can't open keeps its children);
4. where the parent is a shell (`explorer`, `svchost`, `services`, `wininit`, `winlogon`,
   `userinit`, `smss`), has exited or is the kernel, or where the parent is a command shell
   (`cmd`, `powershell`, `pwsh`, `bash`, a console host or Windows Terminal) and the process is
   a windowed program (the GUI subsystem in its PE header: Chrome or Notepad started from cmd,
   but not a compiler or the shell's own console window): `exe:<lowercased image path>`, or
   `exe:<process name>` where its path can't be read. That merges every such process of one
   program (two Chrome windows, Chrome's re-parented children).

The idle process, System, Registry, Memory Compression and Secure System belong to no app; WSL's
and Hyper-V's `vmmem`, which System starts too, are apps. Names and icons (`naming.rs`): a
service by its display name, with "+N services" for the others its process runs, and the generic
icon; a Store app by its manifest's `DisplayName` (`ms-resource:` strings through
`SHLoadIndirectString`: a bare key in the package's `resources`, a path such as
`Start/PkgDisplayName` as its own map), else the package's identity name, with its `Logo`: the
manifest's file where it exists, else its variant of the largest scale, leaving out
high-contrast ones; a program by its version info's `FileDescription`, else `ProductName`, else
the file name without `.exe`, with the icon in its file, extracted at the row's size
(`SHDefExtractIconW`) by the app's `platform/windows/icons.rs`. Programs' and packages' names
are cached per group once read from their file or package; services' are worked out each time,
as their "+N services" changes.

## Memory per app (`memory.stat`, bytes)

| Column | Source |
|---|---|
| RAM in use | `anon + shmem + (kernel - slab_reclaimable) + zswap` (the zswap share is the compressed copy that lives in RAM) |
| File cache | `file - shmem + slab_reclaimable`: page cache and the kernel's caches of file names and details (dentries, inodes), both freed on demand, shown apart |
| Swapped out | `memory.swap.current` |

`slab_reclaimable` is part of `kernel` (capped at it as each group is read, as the two are counted
apart, so a group and its parent use the same value). The kernel
drops it under pressure like page cache, and closing the app doesn't free it either, so it is
file cache for every app, not only closed ones. Linux 5.15's `memory.stat` has no `kernel`
total: RAM in use then has no kernel memory (it stays in Kernel, drivers and unattributed), and
`slab_reclaimable` still counts as file cache, uncapped.

## Memory on Windows (`crates/core/src/windows/memory.rs`)

Each group is one app. Apps plus Free, Compressed memory, File cache and Kernel, drivers and
unattributed sum exactly to `PhysicalTotal`; the page file is outside RAM. Checked on YukaROG
(Windows 11, 16 GB, 2026-11-30) against Windows' own counters, which Task Manager shows:
total, available, commit charge, page file and Memory Compression's working set matched, and
the apps' RAM was within about 1% of every process's `Working Set - Private` (`scripts/test-windows-memory.ps1`).
CI's `windows_memory` example runs on `windows-latest`. It fails unless the parts sum to the
total, and unless they agree with figures read apart from them: Free plus File cache within 2%
of RAM of `PhysicalAvailable`, the named pools within the remainder, the remainder under half
of RAM.

| Row | Windows (Linux: see above and below) |
|---|---|
| Total | `GetPerformanceInfo` `PhysicalTotal × PageSize`: the RAM Windows manages, as `MemTotal` |
| App's RAM in use | Σ `WorkingSetPrivateSize` of its processes from the process table: pages no other process shares. Shared and image pages (DLLs, shared sections) count in no app |
| Free | PDH `Memory\Free & Zero Page List Bytes` |
| File cache | PDH `Memory\Standby Cache {Reserve, Normal Priority, Core} Bytes`: the standby list, freed on demand; system-wide only, so every app's File cache is hidden |
| Compressed memory | the working set of the `Memory Compression` process (System's child): the compression store in RAM. Each app's compressed pages are in it, not in the app's RAM |
| Kernel, drivers and unattributed | `Total - Free - File cache - Compressed memory - Σ apps' RAM`. The counters are read moments apart; where they claim more than the total, the remainder is 0 and the excess comes off Free, then File cache, so the parts still sum to it. It holds the kernel's pools, the modified list, shared and image pages, the System and Registry processes, drivers' memory. Its tooltip names the nonpaged pool, the paged pool's resident part and the modified list (PDH `Pool Nonpaged Bytes`, `Pool Paged Resident Bytes`, `Modified Page List Bytes`); on YukaROG it was 28% of RAM, a third of that the pools |
| Available | `PhysicalAvailable` (free, zeroed and standby) |
| Page file | `NtQuerySystemInformation(SystemPageFileInformation)`: every page file's size and use, summed |
| Commit charge | `GetPerformanceInfo` `CommitTotal` of `CommitLimit` |

The PDH query takes about a second to build, so it is built on the first reading and kept;
a reading then takes about 13 ms (process table, paths of new processes, service list and
counters). If it can't be built, it isn't tried again and memory isn't split by app: the
window shows totals, Free then holding the standby list as well (`PhysicalAvailable`) and
File cache none. A page file that can't be read leaves the Page file bar empty and its
popup row out; the commit charge stays.

What Windows can't give, so it is hidden rather than shown as "n/a" (Seb's decision, #64):

1. **No PSS.** Shared pages aren't split between processes; an app's RAM leaves them out, so
   it is lower than Task Manager's "Working set" and the remainder is larger.
2. **No file cache by app.** The standby list is system-wide: no File cache column; File cache
   is one segment.
3. **No swap by app.** Windows doesn't say how much of a process is in the page file: no
   Swapped out column and no "more is swapped out" in tooltips; the Page file bar is In use and
   Free only.
4. **No compressed share by app.** Compressed memory is one row.
5. **No Left by closed apps.** Nothing is charged to a program after it exits.
6. **No memory pressure.** There is no PSI: no pressure line or chip. The ⓘ popup after Page
   file shows the commit charge instead, Windows' hard limit.
7. **Integrated GPUs' memory** is system RAM the graphics kernel allocates, in no working set:
   it lands in the remainder.

Without the `SebWatchHelper` ETW service running (the portable zip), the Disk, Download and Upload
columns are hidden (`Capabilities::app_disk`, `Host::net`), while the Disk tile still reads PDH
`PhysicalDisk(_Total)`.

## CPU and processes on Windows (`crates/core/src/windows/cpu.rs`)

| Figure | Source |
|---|---|
| App's CPU | each process's `KernelTime + UserTime` from the process table, in cores. Processes come and go, so a group's sum isn't a counter: each process's increase since the last table, matched by PID and `CreateTime`, is added to its group's running total, and the rate is that total's increase. A process not in the last table started since, so all its time counts; what a process used between the last table and its exit is lost |
| CPU tile | `GetSystemTimes`: kernel plus user less idle time over every CPU, so interrupts, DPCs and the kernel's own processes count, which no app does |
| Disk tile | PDH `PhysicalDisk(_Total)\Disk Read Bytes/sec` and `Disk Write Bytes/sec` read raw: a byte count's raw value is its running total. A reading PDH doesn't mark valid keeps the last one, so that refresh shows no disk use rather than the next one jumping |
| Process rows | the app's processes from the same table as its RAM: name (`ImageName`), PID, RAM (`WorkingSetPrivateSize`), CPU (as on Linux: two reads one refresh apart) |
| Details line | started: `CreateTime` in local time; the image path in place of the command line (#71), the home folder as `~`; no user |

An app's RAM is its processes' sum from one table, so its processes add up to it exactly: no
"Not attributed to processes" row for memory. Checked on YukaROG (16 threads, 2026-11-30)
against Windows' own counters (`scripts/test-windows-cpu.ps1`: a one-core busy loop and a
steady 8 MB/s writer over 8 s): the loop's row 1.01 cores (`TotalProcessorTime`: 1.00), the
whole system 3.14 cores (`Processor(_Total)`: 3.34, its window a little longer), the Disk tile
8.1 MB/s (`PhysicalDisk(_Total)`: 8.1), start time to the second, the apps' sum within the
whole. The query builds come before the table is read, so the first interval isn't
stretched by them.

## Drill-down: processes inside an app

Read only for expanded apps (`crates/core/src/linux/processes.rs`), from each of the app's groups'
`cgroup.procs`. Per-process memory is PSS from `/proc/<pid>/smaps_rollup`, so shared pages are
split rather than counted twice.

| Column | Source |
|---|---|
| Name, PID | `/proc/<pid>/stat` `comm`; a 15-byte `comm` may be cut by the kernel, so it is completed from the base name of `cmdline`'s `argv[0]`, else of `exe`, when that starts with it (else it stays) |
| RAM | `Pss_Anon + Pss_Shmem` (the per-process part of RAM in use; file pages are file cache) |
| Swapped out | `SwapPss` |
| CPU | `utime + stime` from `/proc/<pid>/stat`, two reads one refresh apart, in cores |
| Details line: user | the real UID, the first on `/proc/<pid>/status`'s `Uid:` line, named by `getpwuid_r` (the number when it has no name); shown only when it isn't the user running SebWatch |
| Details line: started | `starttime` (field 22) of `/proc/<pid>/stat`, in ticks since boot, divided by `USER_HZ` (100) and added to `btime` from `/proc/stat`; local time, the date added when not today and the year when not this year |
| Details line: command line | `/proc/<pid>/cmdline`, its NUL-separated arguments joined by spaces (empty ones dropped), each argument in the home folder starting with `~`; none for a kernel thread or zombie |

The user and the command line are read once per process: while a process has the same PID and
start time as in the last refresh, they are kept from it, and so is its name while `comm` is
unchanged.

- An app of several groups shows each group with its sums over its processes.
- **Not attributed to processes**: the app's RAM in use minus its processes' RAM, so the rows
  sum to the app's total. It holds the group's `kernel` and `zswap`, which no process owns (on
  a live system the processes' PSS matched each group's `anon` within 1%), and the memory of
  processes whose `smaps_rollup` can't be read (`ProcessRow::unreadable` holds why:
  `PermissionDenied` for another user's process, such as a root helper). Floored at 0: PSS
  splits pages shared with other apps, which the cgroup charges to one, so the processes can
  add up to more than the app; `DrillDown::over_charge` holds by how much.
- A process that exits between reads is dropped; a new process, or a PID reused by a new
  process (different start time), shows zero CPU for one refresh. A process whose
  `smaps_rollup` can't be read shows CPU but no memory.

## System rows (`/proc/meminfo`, kB)

Apps plus Free, Zswap pool, system file cache and Kernel, drivers and unattributed sum exactly to `MemTotal`; swap is outside RAM.
`MemFree` and the per-cgroup charges are read moments apart; where they claim more than
`MemTotal`, the remainder and the system file cache are 0 and the excess comes off Free, then
the running apps' file cache, the biggest first (Left by closed apps keeps its own, which its
groups sum to), so the parts still sum to it, as on Windows (#147). After such a cut, which
cache survived is unknown, so File cache's tooltip names no kernel caches. Should the apps' RAM
in use and the Zswap pool alone claim more than `MemTotal` (on Windows: the private working
sets and compressed memory more than `PhysicalTotal`), nothing is left to cut: the sample is
shown as read, its parts over the total, and the bar scales them to fit.

| Row | Value |
|---|---|
| Free | `MemFree` |
| Zswap pool | `Zswap` minus every app's `zswap`: only the part of the compressed pool no app accounts for (each app's share is already in its RAM in use; `Zswapped` is how much the pool holds) |
| File cache | `Buffers + Cached - Shmem + KReclaimable` (`SReclaimable` before Linux 4.20, which has no `KReclaimable`): everything the kernel frees on its own, system-wide (#166). The page cache part is on the same basis as a group's `file - shmem`: shared memory and tmpfs are out, and so are lazily freed (`MADV_FREE`) anonymous pages, which sit on the file LRU lists but stay in their app's RAM in use (`anon`), so `Active(file) + Inactive(file)` would count them twice. It includes dirty and writeback pages, which the kernel writes out before it frees them (Windows' Standby list leaves its modified pages out), and any mlocked file pages |
| System file cache | File cache minus every app's file cache (Left by closed apps included), between 0 and the remainder below: what no cgroup is charged for, such as the root group's page cache (kernel-initiated reads, early boot), block device buffers, reclaimable kernel memory outside the slab (some GPU drivers' pools) and reclaimable slab no cgroup is charged for. It takes from Kernel, drivers and unattributed down to 0; should the apps' file cache, read moments apart, exceed File cache, the apps keep theirs and it is 0 |
| Kernel, drivers and unattributed | `MemTotal - MemFree - Zswap pool - sum(apps' RAM in use + file cache) - system file cache` (Left by closed apps included): memory no cgroup is charged for and the kernel can't free on its own (boot allocations, unreclaimable kernel memory, GPU driver memory), and whatever the per-cgroup counters miss |
| Available | `MemAvailable` |
| Pressure | `/proc/pressure/memory`, `some avg10` (the swap popup's first line) |

## CPU and disk

Two reads per leaf, one refresh interval apart (`crates/core/src/linux/cpu_io.rs`); each rate is the
counter's increase divided by the interval. Results are keyed by the group's path relative to
the cgroup root, the same key the memory numbers use.

| Column | Source |
|---|---|
| CPU | `cpu.stat` `usage_usec`, shown in cores (1.00 = one core busy) |
| Disk read | `io.stat` `rbytes`, summed over devices, bytes/s |
| Disk write | `io.stat` `wbytes`, summed over devices, bytes/s |

- A group with no `io.stat` (io controller not enabled for its subtree) shows disk "n/a".
- A group new since the last read shows zero for one refresh: its counters cover its whole
  life, not the interval. A group that vanished is dropped. A counter that went down (a new
  group reusing the path) counts as zero.

## Network (`crates/net`, `crates/core/src/net.rs`, `crates/core/src/linux/net.rs`)

Linux keeps no per-app or per-process network counters a user can read, so a small privileged
helper, `sebwatch-net`, counts them with BPF programs attached to the root cgroup
(`crates/net/src/bpf.rs`), and the app reads its counters each refresh over
`/run/sebwatch/net.sock`. Rates are two reads apart, as for CPU and disk (`net::rates`).

| Column | Source |
|---|---|
| Download | `cgroup_skb` ingress: the length of every packet received, IP header included, bytes/s |
| Upload | `cgroup_skb` egress: the same for every packet sent |

- **Per app**: each packet is charged to its socket's cgroup (`bpf_skb_cgroup_id`), keyed by
  the cgroup directory's inode; an app sums its groups.
- **Per process**: a `cgroup/sock_create` program tags each new inet socket with the PID that
  made it; a socket a listener accepts takes its listener's. Each packet adds to its socket's
  (cgroup, PID), and a process row shows the pair of the group it is listed under, so a process
  moved to another group keeps its older sockets' traffic in the first. Traffic on sockets whose
  maker has exited, or handed over from another app, shows on "Not attributed to processes"
  when the app has that row for its memory; traffic alone doesn't add the row, which would come
  and go with the rates. The helper drops processes that have exited from its counters each
  time it answers. It reads the process counters, then the cgroups': a burst between the two
  reads shows in its app one refresh before its process, so for that refresh the processes can
  add up to more than their app and the leftover row shows zero. Raising the app to its
  processes' sum instead would count the burst twice.
- **PID reuse**: the tag is the PID alone (its start time isn't readable from these programs
  without kernel-version-specific offsets). When a process exits while a child still uses a
  socket it made, and a new process in the same cgroup gets its PID, that socket's traffic
  shows on the new process. Rare: PIDs are reused only after the kernel's PID range wraps.
- **Connections older than the helper**: sockets made before its first start have no PID tag,
  so their traffic counts for their app but goes to "Not attributed to processes" until they
  close. The programs and counters are pinned in `/sys/fs/bpf/sebwatch-net-<n>`, so they stay
  attached when the helper exits a minute after SebWatch closes, and new sockets are tagged in
  the meantime; uninstalling detaches them.
- **Not counted**: loopback (`ifindex` 1), which is all traffic to this PC's own addresses;
  traffic with no socket of a process (forwarded packets, NFS and WireGuard's outer packets in
  the kernel). A userspace VPN (Zscaler) shows the traffic under the app and again, encrypted,
  under the VPN client.
- **Rates**: the first answer is the baseline and shows zero. After that a key new since the
  last answer counts from zero, so a transfer that started and ended between two refreshes still
  shows. Each answer names its counters' generation (the counter map's kernel id); when it
  changes (the programs were attached anew) the answer is a new baseline. An answer must end in
  its `end` line, so one cut off mid-write is dropped rather than read as counters that went
  down. A counter that went down anyway (an entry evicted from its maps of 8192 groups and 8192
  processes, then made anew) counts as zero.
- **Without the helper** (not installed, or its programs failed to load): the Download and
  Upload columns are hidden. Where the helper sits beside the app (the AppImage, `scripts/install`)
  the ☰ menu's Network section offers **Enable…**, which asks for the admin password (`pkexec`)
  and runs `sebwatch-net --install`; it offers **Update to <version>** the same way when the
  helper answering is older than the app (the version in its answer's header); not where the
  rpm's socket unit is installed, since the package owns the helper there. The section shows
  "Enabling…" until the new helper answers (checked on its own, so also while SebWatch is
  paused), or "Not answering" after 10 s.

### Disk and network on Windows (`crates/net/src/windows.rs`, `crates/core/src/windows/net.rs`)

Windows exposes per-process physical disk I/O and per-process TCP/UDP byte counts only through
privileged kernel ETW, so `sebwatch-net.exe` runs as the **`SebWatchHelper`** Windows Service
(installed unconditionally by the per-machine MSI, #122; `--console` and `--pipe <name>` run it
in the foreground for standalone tests). It claims `\\.\pipe\sebwatch-net` first
(`FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_ACCESS_DUPLEX`, `PIPE_REJECT_REMOTE_CLIENTS`, protected
DACL granting `LocalSystem` and `Administrators` full control and `Authenticated Users` read-only
access) so a stray invocation cannot stop the live service's trace, and then opens a dedicated
real-time kernel trace session (`SebWatchETW` with `EVENT_TRACE_SYSTEM_LOGGER_MODE`, so it never
collides with `NT Kernel Logger`). Clients connect read-only with `SECURITY_ANONYMOUS`, verify
with `GetSecurityInfo` that the pipe is owned by `LocalSystem` or `Administrators`, and close the
handle as soon as they read `\nend\n` so the server's bounded overlapped read detects disconnect
before tearing down the connection (without a blocking `FlushFileBuffers` thread).

| Column | Source |
|---|---|
| Disk (app and process) | ETW `DiskIo` Read (10) and Write (11) `TransferSize`, bytes/s. Completions often fire in DPC/System context, so each transfer is attributed to `IssuingThreadId` (mapped via `Thread` `Start`/`DCStart`/`End` events with a negatively-cached `OpenThread` + `GetProcessIdOfThread` fallback). When `IssuingThreadId` resolves to `System` (`PID 4`, Cache Manager lazy-writer flushes of buffered writes) or is unresolved, `DiskIo`'s `FileObject` (actually the kernel `FileKey`) is matched through a two-step `FileIo` (v2/v3) correlation: `FileIo_Create` (64) records `FileObject -> PID`, and `Read`/`Write`/`Cleanup`/`Close` (67/68/65/66) bind `FileKey` to that PID (retaining `FileKey` past handle close for deferred lazy-writer flushes until `FileDelete` 35 or bounded LRU eviction, and leaving files opened by multiple PIDs unattributed rather than miscrediting one) |
| Download | ETW `TcpIp` and `UdpIp` IPv4 (11) and IPv6 (27) Receive `size` field per `PID`, bytes/s |
| Upload | ETW `TcpIp` and `UdpIp` IPv4 (10) and IPv6 (26) Send `size` field per `PID`, bytes/s |

- **Protocol**: speaks the same OS-neutral protocol 1 as Linux, adding `capabilities disk`,
  `disk <pid> <read> <write>`, and `pid_gen <pid> <gen>` lines alongside `process <pid> 0 <rx> <tx>`
  (Linux helpers omit `disk` and `pid_gen` lines and remain 100% compatible).
- **Per app and per process**: `sebwatch-core` maps each PID onto its Windows `GroupKey` from the
  current process table and keeps identity-aware monotonic accumulators keyed by
  `(PID, CreateTime)` for both apps and process rows, so exiting children never drop an app's
  counter and a reused PID never subtracts the exited process's higher counter. In the helper,
  `Process Start` increments a per-PID monotonic generation (`pid_gen`) and clears a reused PID's
  counters immediately; exited PIDs are retained for 15 s before pruning. When an already-seen
  child exits between refreshes and its `pid_gen` proves the PID has not been reused, its final
  retained delta is folded into its surviving app once; if `pid_gen` changed between the process
  table read and the pipe read, the delta is skipped rather than attributed to the old process.
  Short-lived children that both start and exit between two refreshes without ever appearing in a
  process table are not attributed to an app. When the helper restarts (`generation` changes),
  baselines reset cleanly without spikes or drops; up to two consecutive transient pipe errors
  keep the last state (holding rate timestamps steady so recovery divides by the full elapsed
  interval) before hiding the columns.
- **Not counted and ETW specifics**:
  - Loopback is excluded: IPv4 `127.0.0.0/8`, IPv6 `::1` and `::ffff:127.0.0.0/104`, and
    self-to-self packets where `saddr == daddr` (non-unspecified).
  - `TcpIp`/`UdpIp` report ETW's `size` field for TCP and UDP only (no ICMP or raw sockets).
  - `DiskIo` counts physical storage I/O rather than cached RAM reads/writes. Files opened before
    the helper started (missing `FileIo` Create), pagefile I/O, and NTFS metadata writes flushed
    by `System` (`PID 4`, in no app) stay outside any app, so the whole-disk PDH tile
    (`PhysicalDisk(_Total)`) can exceed the apps' sum.
- **Without the helper** (portable zip, or the service is stopped): `Capabilities::app_disk` is
  `false` and `Host::net()` returns an error, so the Disk, Download and Upload columns stay
  hidden while the Disk tile continues to read PDH `PhysicalDisk(_Total)`. There is no in-app
  Enable button on Windows (`platform/windows/net_helper.rs` returns `bundled() == None`).

## GPU

- **NVIDIA** (`crates/core/src/linux/nvidia.rs`): first the dGPU's runtime PM status
  (`/sys/bus/pci/devices/<addr>/power/runtime_status`); `suspended` shows "asleep" and NVML is
  not loaded, so the GPU stays asleep. Otherwise `libnvidia-ml.so.1` is loaded at runtime and
  NVML is initialised, read and shut down (an open session would keep the GPU awake). No NVIDIA
  GPU, no library or a failed init: no NVIDIA section.

  NVML is read every refresh (2 s) while the last reading showed use: utilisation above 0%, or
  an app with VRAM or GPU %. When it showed the GPU idle, NVML is read only every 10 s and the
  refreshes in between show that last reading. Each NVML start talks to the driver and may
  restart its idle timer, so reads every 2 s could keep an idle dGPU from ever reaching runtime
  suspend; 10 s leaves it room to. Not measured (#23): on Seb's PC other apps and an HDMI monitor
  on the dGPU keep it awake anyway; `scripts/dgpu-sleep` measures it on a PC where nothing else
  holds the dGPU. Between those reads the sysfs status isn't checked either, so an idle GPU shows
  "asleep", or an app starting on it shows up, up to 10 s late. An asleep GPU is still checked
  every refresh: that reads only sysfs.

  | Column | Source |
  |---|---|
  | VRAM per app | `nvmlDeviceGetComputeRunningProcesses_v3` and `GraphicsRunningProcesses_v3`; a PID in both counts once |
  | GPU % per app | `nvmlDeviceGetProcessUtilization` SM %, averaged per PID over the refresh interval |
  | Device totals | `nvmlDeviceGetMemoryInfo` used/total, `GetUtilizationRates` gpu %, `GetPowerUsage` mW |

  PIDs map to apps through `/proc/<pid>/cgroup` (`0::/<path>`), the same key as CPU and disk;
  each app's numbers are the sum over its processes.
- **Intel / AMD** (`crates/core/src/linux/drm.rs`): the GPU is the first card under `/sys/class/drm`
  whose driver is `i915` or `xe` ("Intel") or `amdgpu` ("AMD"), the boot display one first.
  Each open DRM file is a client listed in `/proc/<pid>/fdinfo/<fd>`; only clients whose
  `drm-pdev` is that GPU count.

  | Figure | Source |
  |---|---|
  | Busy % per app | each engine's `drm-engine-<name>` ns increase over the refresh, divided by the interval and by `drm-engine-capacity-<name>` (default 1), summed over the app's clients; the busiest engine (usually render), as `intel_gpu_top` shows a client |
  | GPU tile | the whole GPU from the driver: 100 % less the share of the refresh it spent idle in RC6 (i915 `/sys/class/drm/card<N>/gt/gt0/rc6_residency_ms`, else `power/rc6_residency_ms`; xe `device/tile0/gt0/gtidle/idle_residency_ms`), or amdgpu's `device/gpu_busy_percent`; without either, the busiest engine summed over every client read |
  | GPU memory per app | `drm-resident-<region>` summed, else `drm-total-<region>`, else the older `drm-memory-<region>`, summed over the app's clients; the GPU page's Intel (or AMD) bar (#96). An integrated GPU keeps this memory in RAM, so it is already in the app's RAM in use and the RAM bar; the bar's total is the apps' sum and it has no free part. Clients that can't be read (KWin's) are left out. The bar names every app among its five biggest that has a colour; its biggest always gets one |

  - **Clients**: a client is counted once by `drm-client-id`, for the lowest PID holding it (fds
    passed to a child or duplicated); its PID maps to the app through `/proc/<pid>/cgroup` as
    for NVIDIA. A client new since the last refresh shows no busy time for one refresh.
  - **Only the user's own processes**: another user's fds can't be read. Neither can a process
    of the user's that has extra privileges: the kernel makes it non-dumpable. **KWin**
    (`kwin_wayland` holds `CAP_SYS_NICE`) is one, so its compositing, usually most of the
    iGPU's work, is not in its row. An app with an unreadable process whose readable clients
    were idle shows "n/a" rather than "—" or "0" (KWin); hovering the cell, and its row's
    accessible text, say why: "Privileged: unreadable", then "In the GPU tile" where the tile's
    figure comes from the driver. Other users' processes (system services) aren't looked at and
    show "—".
  - **The tile and the apps don't add up.** The tile is the whole GPU, so it includes KWin and
    any other unreadable process; the apps' cells are each one app's busiest engine, from
    fdinfo. The tile is usually well above the apps' sum: on Seb's PC with a window animating it
    read 38 % while the readable apps summed to 6 %, the rest mostly KWin compositing. RC6 also
    counts time the GPU is awake but not running work (it waits a moment before it sleeps), so
    the tile is "how much of the time the GPU was awake", a little above the busiest engine
    `intel_gpu_top` shows (which needs root for the whole-GPU view). Two sums can't match for
    another reason too: apps busy on different engines at once each count in full.
  - **Memory** on i915 is charged to the app's cgroup: buffers are shmem pages, charged to the
    process that allocates them, so they are already in its RAM in use (`shmem`). Checked
    2026-11-17: `glxgears` alone in a scope held 59 MB `drm-resident-system0` and its scope's
    `memory.stat` had 74 MB `shmem` beside 9 MB `anon`. That is why the GPU page shows it in its
    own bar and the window adds it to no RAM total. `xe` and `amdgpu` keep system memory in TTM
    pages, which (unverified here, no such GPU) count in Kernel, drivers and unattributed
    instead. A discrete card's own memory is its regions named `vram*` (amdgpu, xe) or with
    `local` (i915's `local0` and `stolen-local0`), summed over the same apps as the bar's
    total, which then says how much is dedicated and how much is shared from RAM. An AMD APU's
    `vram` is a carve-out of RAM, not dedicated: an APU is a card whose driver sets
    `AMDGPU_IDS_FLAGS_FUSION`, asked on its render node (`DRM_IOCTL_AMDGPU_INFO`,
    `AMDGPU_INFO_DEV_INFO`). KFD's topology no longer tells: since 6.7 an APU's GPU node lists
    no CPU cores. Only the card shown is asked (opening a render node can wake a suspended
    card). The check needs the render node opened read-write: a user who can't (not in the
    `render` group and without the seat's access) gets the card counted as not an APU, and an
    APU's carve-out shows as its apps' dedicated memory. No file anyone can
    read tells an APU reliably (sysfs has no such flag, and KFD's topology stopped), so there is
    no fallback.
  - **Cost**: finding a process's DRM files means a `readlink` of every open fd, about 13 000 on
    a desktop (27 ms). `drm::Scanner` remembers each process's DRM fds and searches only new
    processes, and every process every 15th refresh (30 s), so a running process that opens the
    GPU late shows within 30 s; a refresh otherwise takes about 3 ms.

### GPU on Windows (`crates/core/src/windows/gpu.rs`)

Every vendor is read the same way, from the counters Task Manager shows, through one PDH query
of four wildcard counters (`windows/pdh.rs`, shared with memory). DXGI `EnumAdapters1` lists the
cards once: vendor (`VendorId`: 0x10DE NVIDIA, 0x8086 Intel, 0x1002 AMD), `DedicatedVideoMemory`
and the LUID, which joins each counter instance (`pid_<pid>_luid_0x<high>_0x<low>_phys_<n>…`) to
its card. Microsoft's Basic Render Driver (the software flag, vendor 0x1414) is skipped. The
NVIDIA card fills the NVIDIA column, tile and VRAM bar; the Intel or AMD card with the most
dedicated memory fills the Intel (or AMD) column and tile.

| Figure | Windows (Linux: see above) |
|---|---|
| GPU % per app | PDH `GPU Engine(*)\Utilization Percentage`, summed over the app's processes per engine (physical adapter and engine number); the busiest engine, as on Linux |
| GPU tile | the same over every process on the card, kernel's included: its busiest engine, as Task Manager's GPU graph |
| VRAM per app | PDH `GPU Process Memory(*)\Dedicated Usage` summed over the app's processes. NVML under WDDM gives no per-process memory (`n/a` for every process, #110), so it isn't used |
| Intel or AMD memory per app | `Dedicated Usage` plus `Shared Usage` (RAM the card reaches) of the same counter set |
| VRAM used / total | PDH `GPU Adapter Memory(*)\Dedicated Usage` of the card; DXGI `DedicatedVideoMemory`, which leaves out what the driver reserves (5955 MiB on a 6 GB RTX 2060) |

- **VRAM bar from 1 GB.** The NVIDIA card's dedicated memory is the VRAM bar, as on Linux.
  Without an NVIDIA card, an Intel or AMD card with at least 1 GB of dedicated memory takes the
  VRAM bar instead of its own memory bar, titled "AMD GPU" (or "Intel GPU"), its apps' VRAM their
  dedicated usage. An integrated GPU's few hundred MB of "dedicated" memory (128 MB on an Intel
  UHD) is a carve-out of RAM and gets no VRAM bar (Seb's decision, #64).
- **A sleeping GPU.** An Intel UHD iGPU in D3 stayed in D3 through 30 reads 600 ms apart,
  power state sampled every 200 ms (YukaROG, 2026-11-30; `scripts/test-windows-gpu.ps1`).
  Whether these counters wake a sleeping NVIDIA dGPU is unmeasured: YukaROG's RTX 2060 drives
  the display and stayed in D0. Every card is read each refresh (`live.rs`' 10 s pacing of an
  idle NVIDIA GPU is Linux's only) and the window never says "asleep" on Windows.
- **No NVML on Windows.** Under WDDM it has no per-process memory (`n/a` for every process,
  #110), nothing else it gives is shown (power is shown nowhere), and its init can wake a
  sleeping dGPU; so it isn't loaded, and every figure comes from PDH and DXGI.
- **Checked** on YukaROG (Windows 11, RTX 2060 and Intel UHD, 2026-11-30) against Windows' own
  counters read just after: VRAM in use 861 MiB against Windows' 861, the apps' VRAM 1302 MiB
  against 1306 for every process on every card (the kernel's processes are in no app), busy %
  equal (idle). `scripts/test-windows-gpu.ps1` runs these checks.
- **Cost**: building the query and listing the cards takes about 130 ms once, on the first
  reading; with 534 engine instances a reading then takes about 9 ms (PDH re-expands the
  wildcards at each collect, so processes started since show up at once) and 1.8 MB. A card
  without counters, or no hardware GPU, isn't tried again.

## Disk space by folder (`crates/core/src/linux/disk.rs`, `crates/app/src/disk.rs`)

The Disk page (#96).

| Figure | Source |
|---|---|
| Drives | `/proc/self/mounts` lines on a `/dev/` device other than `/dev/loop*` (snaps), each device and btrfs subvolume (`subvol=`) once at its first mount point (bind mounts share one), of at least 1 GB; the label is the drive's `device/model` in sysfs (the partition's parent for a partition), else the filesystem type |
| Used, total | `statvfs`: total `f_blocks × f_frsize`, used `(f_blocks − f_bfree) × f_frsize`, the same as `df` |
| Folder size | every file under it on the same filesystem (`st_dev` equal to the drive's top folder; other mounts are left out), as the space it takes on disk (`st_blocks × 512`, so sparse files count what they hold); a file with several hard links counts once, where it is met first; each folder's own entries count too. Symlinks are not followed: each folder is opened from its parent's handle (`openat`, `O_NOFOLLOW`) and its filesystem checked on the open handle, so a folder swapped for a link mid-scan can't lead a scan as root elsewhere. Folders that can't be read count as empty |
| Other used space | the drive's used space at the scan less the scan's total: folders this user can't open (root's, other users'), other btrfs subvolumes (each its own `st_dev`), and what the filesystem keeps for itself (journal, metadata). Scanned as admin, only the last two are left |
| Free | total less used, at the scan; the line beside the chart shows used and total now |
| Other folders | per parent, its size less the folders shown: folders under 5% of the centre (the drive's used space at the top, or the folder zoomed into) and the files directly in it |
| Row % | the row's share of what the ring shows: the whole drive (total at the scan) at the top, Free included; zoomed in, the folder zoomed into. Each figure matches its arc |

Folders under 1 MB are kept only in their parent's size, so a scan of a system disk keeps a few
thousand folders in memory instead of every one. The scan runs on its own thread when the page
shows a drive without a scan or with one over a day old, and on Rescan; its progress (files and
bytes so far, against the drive's used space) updates the page four times a second. Scans
asked for while another drive's runs wait, one per drive, until they run, are cancelled (the
waiting drive shows "Waiting for <drive> to finish" and Cancel) or their drive goes: the drive
shown first, then Rescans and scans as admin in the order asked; one that waited only because
its drive showed is dropped once another drive shows. A drive whose last scan was cancelled or
failed isn't scanned again until Rescan, however often it shows; each drive's failure shows on
it until its next scan. The scan opens the mount point itself without following a link, and
takes the used and total space and the filesystem's id (`f_fsid`, from its UUID and on btrfs
its subvolume) from that open handle; a scan whose id isn't the one mounted when it was asked
for, or isn't the one mounted when it ends, fails ("Another drive was mounted here"), and a
drive's chart shows only a scan of the filesystem mounted there now. Each scan is saved,
readable by this user only (a fresh 0600 file in a 0700 folder, both set even when they were
there before) in
`$XDG_CACHE_HOME/sebwatch/disk/<mount point, / as %2F>` (a line per folder, `<depth> <size>
<name>`), and loaded at start only for the filesystem with that id, so another drive mounted at
the same path starts unscanned.

**Scan as admin** runs `pkexec <sebwatch> --scan-disk <drive>` (from an AppImage, the AppImage
file: root can't open this user's FUSE mount): the same scan as root, writing `progress <files>
<bytes>` every 250 ms and then the scan to its stdout, which the window reads while draining its
stderr. Cancel kills pkexec while it still asks for the password; once the scan runs as root,
this user can't signal it, so Cancel closes the pipe and the root process ends at its next
progress line. pkexec's 126 (prompt dismissed) leaves the last scan; its 127 with "Not
authorized" shows "Not allowed to scan as admin.", any other failure "The scan as admin failed:"
and pkexec's last line.

## End and Kill (`crates/app/src/platform/linux/ending.rs`)

What a selected row stands for: an app is its cgroups, a child group its own cgroup, a process
its PID. Only the user's own processes; SebWatch has no root.

- A cgroup that is a `.scope` or `.service` of the user's own systemd (under
  `user@<uid>.service`) is a unit. **End** stops it (`StopUnit` on the session bus, mode
  `replace`), so systemd sends SIGTERM to every process in it and waits as the unit says.
  **Kill** writes `1` to its `cgroup.kill`, which SIGKILLs every process in it at once.
- Any other cgroup (the login session's `session-N.scope` of the system's systemd, a group
  nested inside a unit) is signalled process by process: its `cgroup.procs` owned by the user
  (the owner of `/proc/<pid>`) get SIGTERM for End, SIGKILL for Kill; other users' are left.
- A process gets SIGTERM for End, SIGKILL for Kill, if the user owns it.
- Refused, with the reason in the row's menu: a group or process with none of the user's
  processes ("Owned by root: SebWatch can only end your own processes."), one that has exited,
  `user@<uid>.service/init.scope` (the systemd running the session), and rows that are memory
  rather than processes (Not attributed, Closed apps).
- End asks first for the desktop's own parts: units under the user's `session.slice` (Plasma,
  KWin, portals) and the login session's scope, or a process in one.
- After End or Kill the window checks every 250 ms whether anything is left: a unit's
  `cgroup.procs`, or the process's `/proc/<pid>/stat` (a zombie counts as gone).

### On Windows (`crates/app/src/platform/windows/ending.rs`)

No signals and no group to kill at once. An app is its processes as grouped in
`crates/core/src/windows/apps.rs`, read again when End or Kill is offered; a process row is its PID
and its start as the reading saw it, so a PID reused since is refused as exited. Each process is
opened then and held, so a PID reused later is never touched.

- **End** posts `WM_CLOSE` to the top-level windows of its processes (as `taskkill` without `/F`),
  and to the ApplicationFrameHost frame around a Store app's window (the frame whose child window
  is the app's). For a service row it stops every service its processes run, the "+N services"
  the row shows (`ControlService(SERVICE_CONTROL_STOP)`); all are tried, then the first failure
  shows. No window closed and no service asked: "No window".
- **Kill** terminates its processes (`TerminateProcess`), newest first so children go before the
  parents that would restart them. For an app it then reads the table again every 50 ms for up
  to 1.5 s and terminates, newest first, the processes they started since the plan, and theirs,
  with the same refusals; processes that ran before (Explorer's or a terminal's earlier apps)
  are left. Those it terminates are held and checked with the rest.
- **Refused**, with the reason in the row's menu: the idle process, System, `csrss`, `wininit`,
  `winlogon`, `smss`, `lsass`, `services` and `dwm`, which runs under its own account and which
  Windows restarts ("System process"); processes whose token's user isn't this one, or which
  can't be read and are outside this session ("Another user's"); this user's that can't be opened
  to terminate (elevated: "Needs admin"); a service this user may not stop ("Needs admin"). Kill
  on a service row, whose process is the system's, is refused while End stays: the menu shows
  "Kill: Another user's" in place of Kill, the Kill button is hidden and Shift+Delete does
  nothing.
- **Asks first** before End: `explorer`, `sihost` and `ShellExperienceHost`.
- Failures in a few words: "Access denied", "Other services need it", "Busy", else "Error N".
- After End or Kill: every 250 ms, a 0 ms wait on each held process; a service row has ended when
  its services have stopped, even where their shared process lives on.

## In the window (`crates/app/src/model.rs`, `live.rs`)

- **RAM bar**: what is in use, then what the kernel frees on its own, then Free: the five
  biggest apps in their own colours, Other apps (the rest's RAM in use), Left by closed apps
  (its RAM in use; solid, its own colour), Zswap pool, Kernel, drivers and unattributed, File
  cache (everything the kernel frees on its own, system-wide: `Buffers + Cached - Shmem +
  KReclaimable`, every app's file cache plus the system file cache; hatched) and Free; the
  shares add up to `MemTotal`. Its title's used is `MemTotal` less Free and File cache: the
  solid part, as the kernel frees file cache on demand (#164), the root group's page cache and
  reclaimable kernel memory outside the slab included (#166). Apps' memory, shared memory and
  tmpfs, the zswap pool and unreclaimable kernel memory stay used. In every bar a part of 0 bytes is left out, bar and legend; a part
  read on a bar whose total is 0 (no swap) stays in the legend, without width. Should the parts
  still claim more than the bar's total, their shares shrink to fit, so a bar never runs past
  its card; the legend keeps their sizes, the tooltips' % the share of the bar they fill. Each segment's tooltip is its name, size and share of the bar; an app's
  adds its zswap ("incl. zswap N") and swap, and File cache's how much of it is kernel caches of
  file names and details and other reclaimable kernel memory ("incl. kernel caches N":
  `KReclaimable`, or `SReclaimable` before Linux 4.20; at most File cache).
- **Left by closed apps** is not an app: it is never among a bar's named apps or Other apps,
  and its row is the table's last, whatever the sort. Its tooltip gives how many apps it holds
  and splits it into Shared memory (`shmem`: tmpfs files, memfd and SysV shared memory), Kernel
  (unreclaimable kernel memory), zswap and In use (the rest, by running programs), as a grid of
  sizes left out at zero; its file cache counts in File cache, which the tooltip's last line
  says ("+N in File cache"). Expanded, it lists the exited
  groups it holds, each with its RAM, swap and file cache. Its swap, when
  it has some, is its own segment in the swap bar too.
- **Swap bar**: the five biggest apps by swap, Other apps, and free swap (`SwapTotal` minus every
  app's swap).
- **Windows** has no Swapped out or File cache columns (`Capabilities::app_swap_and_cache`), a
  Page file bar of In use and Free, and a popup "Page file and commit charge" with two rows,
  Page file and Commit charge (see Memory on Windows).
- **Memory pressure and swap** (popup of the ⓘ button after the Swap title, on Linux):
  - Pressure: `some avg10` of `/proc/pressure/memory`, the share of the last 10 s some task
    waited for memory ("Some · 3% waiting"). High from 10%, Some from 1%, else None; High also
    shows the "Memory pressure high" chip. Left out when the kernel doesn't track pressure (no
    file).
  - Swap: used and total as the swap bar's title (every app's swap plus Closed apps', of
    `SwapTotal`).
  - zswap: `Zswapped` (the pages zswap holds) in `Zswap` (its pool in RAM). zswap counts as on
    when `/sys/module/zswap/parameters/enabled` is `Y` or it holds pages; left out when it is
    off or nothing is in swap.
  - On disk: the used swap less `Zswapped`. Left out while nothing is in swap.
  - Most in swap: the three apps with the most `memory.swap.current`, in their bar colours
    (Closed apps left out: there's nothing to close), each with its RAM in use and its swap:
    what closing it would free. Not its file cache, which the kernel drops anyway when it
    needs the RAM.

  The lines above "Most in swap" are a list of key and value rows (`InfoRow`), so another
  platform can give its own.
- **VRAM bar** (NVIDIA, from NVML, `nvidia.rs`; on Windows also an Intel or AMD card of at least
  1 GB, from PDH, see GPU on Windows): the five biggest apps by VRAM (each app's
  processes summed over its groups), Other apps, Driver and other (used VRAM minus every app's:
  the driver, contexts and processes NVML doesn't list) and Free (total minus used). Apps without
  VRAM are left out. A sleeping GPU isn't read, so its bar shows empty with "GPU asleep"; without
  an NVIDIA GPU there is no bar.
- **Colours**: seven series colours, one per app in every bar and on its table row. They go to
  the RAM bar's five, then to the swap and VRAM bars' apps alternately, rank by rank, so each
  bar's biggest app always has one; a bar names its apps down to the first left without a colour
  and counts the rest as Other apps. A colour stays with its app while some bar names it.
- Every segment's size is in the legend; one of at least 7.5% of its bar, wide enough for it,
  shows it inside too.
- Sizes are binary with KDE's short names (1 GB = 1024 MB); a unit steps up at 1000 of the one
  below, so no figure has four digits.
- CPU tile: on Linux the apps' CPU summed, of the logical cores (on Windows the whole system's:
  see CPU and processes on Windows). GPU tile: the NVIDIA device's busy %;
  with an Intel or AMD GPU, that GPU's busy % first and the NVIDIA one's beside it, each named
  by vendor ("Intel", "NVIDIA") with a dot keyed to its graph line, and the table's GPU column
  becomes two headed "Intel" (or "AMD") and "NVIDIA". With only an Intel or AMD GPU the tile
  shows it alone. A sleeping NVIDIA GPU isn't read: the GPU and VRAM tiles say it is asleep
  ("NVIDIA asleep" beside the Intel figure), and the table's NVIDIA and VRAM columns show "—";
  an NVIDIA driver that doesn't answer leaves "NVIDIA n/a" beside it. Disk tile: on Linux every
  app's read + write; on Windows every physical disk's (see CPU and processes on Windows).
- **Search** matches an app's display name, its grouping name and its groups' names (part of
  them, any case), or a whole PID from its groups' `cgroup.procs`, read every refresh for every
  app (the first group's was already read to name the app).
- Each tile's graph is its last 30 readings (60 s at 2 s), kept in memory only: CPU and GPU as
  a share of the whole (the GPU tile's Intel or AMD line filled, the NVIDIA one a line beside
  it), VRAM of its total, Disk scaled to its own peak in that minute. A
  refresh that didn't happen (the window minimised, a failed reading) is a gap, not a line
  across it; a sleeping GPU's tiles have no graph.
- **Zero, unavailable and stale.** "0" is a reading of zero and "—" a figure that doesn't apply
  (a process's disk on Linux, an app's GPU when it uses none). A figure that couldn't be read says so: a
  group without `io.stat` (the io controller off) has disk "n/a" (on Seb's PC, the services in
  systemd's `session.slice`: plasmashell, KWin, the portals, WirePlumber); on Linux the Disk tile
  sums the groups that have it, and with none anywhere says "unavailable" (on Windows: until the
  disk counters are first read); an NVIDIA GPU that is awake but whose NVML doesn't start or
  answer (the library is there, so it isn't "no NVIDIA driver") makes the GPU and VRAM tiles say
  "unavailable", the VRAM bar "The NVIDIA driver is not answering" and the GPU and VRAM cells
  "n/a"; no readable `cpu.stat` makes the CPU tile "unavailable". An unavailable tile has no
  graph. When a whole reading fails, the last one stays with a warning above the bars:
  "Not updating: the last N readings failed (<error>). Showing the reading from HH:MM:SS."
- **A system that can't split memory by app**: without the memory controller in the cgroup v2
  root's `cgroup.subtree_control`, or without a systemd user session
  (`user.slice/user-<uid>.slice/user@<uid>.service`), a message replaces the table. The bars
  show totals from `/proc/meminfo`: RAM as "Used, not split by app" (`MemTotal - MemFree -
  file cache - Zswap`), zswap pool, file cache (`Buffers + Cached - Shmem + KReclaimable`) and free; swap
  as used (`SwapTotal - SwapFree`) and free; VRAM as used and free. CPU and disk come from the
  cgroup root's own `cpu.stat` and `io.stat`, which cover the whole system.
- An expanded app reads its processes (`processes.rs`) only while expanded; its rows plus
  "Not attributed to processes" sum to its RAM in use. That row's swap is the app's swap minus
  its processes' swap. It adds " · N unreadable" when N processes couldn't be read, and
  " · processes show X more" when their RAM exceeds the app's (its RAM is 0 then). Its tooltip
  lists what it holds: "Kernel memory and zswap", the processes another user runs ("Other user:
  adb (4130302)") and those whose memory couldn't be read ("Unreadable: …"), "Network: exited
  processes" when it has traffic, and "Shared pages: +X" (processes share pages with other
  apps', and the kernel charges each shared page to one app). An app of several groups lists each group, then its
  processes; on Linux disk is known per group so a process shows none, whereas on Windows with the
  ETW helper running each process shows its own disk rate. Download and Upload are known
  per process (see Network); "Not attributed to processes" shows the rest of the app's traffic.
