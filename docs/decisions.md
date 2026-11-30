# Decisions Seb has made

Settled; don't ask again. One line each with the reason. Add a line when Seb settles something new.

- **Build our own, don't wrap an existing monitor:** no existing window app shows a breakdown
  that adds up to total RAM and includes windowless apps (checked: Mission Center, Resources,
  umv; below and systemd-cgtop do it only in a terminal). Seb, 2026-11-15.
- **Name:** SebWatch. Public GitHub repo, `/mnt/Storage/Repos/SebWatch`. Seb, 2026-11-15.
- **Robust and light-weight, elegant and modern, with three themes:** Breeze Light and Breeze
  Dark (looking at home next to the long-established KDE apps on Seb's PC), and one close to
  SebChat's theme. The default follows the system's light/dark. Seb, 2026-11-15.
- **Rust, not C++/Qt:** UI in Slint, like SebChat's PC app. Seb, 2026-11-15.
- **Live only, no recorded history.** Seb, 2026-11-15. Exception: the CPU, GPU, VRAM and Disk
  tiles show the last minute as a small graph, kept in memory only, never saved, and paused while
  minimised (Seb chose history graphs for the tiles, 2026-11-16).
- **Core question the app answers:** "here is where your 12 GB of 16 GB RAM went", with app
  sums that add up and background things such as Android emulators visible. Seb, 2026-11-15.
- **Patch notes with every release:** three sections, New, Improved, Fixes; for users only,
  no system changes; most important items first, each a short bold sentence then a few
  concise explanatory sentences in regular text; other items just concise sentences. Format
  and steps in `docs/release.md`. Seb, 2026-11-15.
- **Main window layout (mockup approved, issue #5):** no summary sentences; the window starts
  with the bars card (pages since #96, below), headline tiles (CPU, GPU, VRAM, disk) to their left (two by
  two in a wide window, all four the same size; Seb, 2026-11-16, #58); the theme
  switcher (System, Light, Dark, SebChat; System follows the desktop's light/dark) in a menu
  behind a menu button, remembered between runs. Seb, 2026-11-15; summary removed and VRAM bar
  added by Seb, 2026-11-16; SebWatch draws its own title bar in each theme instead of the
  desktop's (Breeze Light and Dark close to KWin's Breeze decoration with a 1 px outline and no
  shadow, SebChat close to SebChat's own title bar at 44 px with SebChat's hard drop shadow),
  the menu button moved into it (mockup approved, #98; Seb, 2026-11-30). The app table
  sorts by any numeric column (chevron on the sorted column, click again to reverse,
  remembered), and the swap and VRAM bars name their own top five, an app keeping one colour
  everywhere (mockup approved, #33). A search field above the table (Ctrl+F, Escape clears)
  filters it by app name, group or PID while the bars stay system-wide (mockup approved, #34).
  Seb, 2026-11-16.
- **0.2 mockups (Seb, 2026-11-16):** the window is laid out as proper cards (#66): tiles, one card
  for the bars and one Apps card holding the search line and the table, all with the same outer
  margins; the top and bottom cards line up on both sides, so the menu button no longer takes
  space to the right of the top card; it sits in the top-right corner inside the bars card (since
  #98 in the title bar). Selecting a row (a click; only the arrow expands it) shows
  "End <name>" and "Kill <name>" buttons beside the search box, and the row's right-click menu
  has both too (#63, #42). Pause freezes the whole window (#42). Swap and memory pressure are
  explained in an ⓘ popup by the Swap title, with a "Memory pressure high" chip beside it (#11).
  The Intel iGPU shares the GPU tile with NVIDIA, and the table has "Intel" and "NVIDIA" GPU
  columns (#10). The Name column stays fixed while the value columns scroll sideways (#56).
  Explanations on headers and tiles are one short sentence each, concise and clear, without
  "not X" asides such as "not disk space" (#41). VRAM is "dedicated GPU memory", never
  "NVIDIA GPU memory".
- **Win+Esc binds through KGlobalAccel's `setShortcut` with SetPresent (#85):** a foreign
  shortcut (`setForeignShortcut`) is recorded but stays inactive, so the key does nothing until
  the next login; marking it present makes it work at once. Not `X-KDE-Shortcuts` in the desktop
  file: that sets a default that clashes with System Monitor's and that unbinding can't take back.
- **Bar sizes:** every section's size is in the legend; wide sections also show it inside the
  bar (mockup approved, #87). Seb, 2026-11-25.
- **Clicking a bar section:** an app's section selects and scrolls to its row; Other apps
  expands the fold; other sections do nothing (mockup approved, #88). Seb, 2026-11-25.
- **A daemon or root helper is allowed** where a feature needs one (such as per-app network
  traffic, #70); there is no "no daemon, no root" rule. Seb, 2026-11-30.
- **RAM bar order, and what closed apps leave (mockup approved, #100):** the bar reads used,
  then what the kernel frees on its own, then free: File cache sits last before Free, and
  whatever the kernel frees on its own counts as file cache. Memory exited apps leave that it
  can't free is "Left by closed apps", solid, with no "cache" in its name; its popup says it
  doesn't free itself and gives the size of each part (RAM-backed files and shared memory,
  kernel memory, in use by running programs; zswap when it holds some) with a few words on
  what frees it, with no list of folders or apps. Seb, 2026-11-30.
- **Running apps' reclaimable kernel caches are file cache too (#100):** `slab_reclaimable`
  moves from every app's RAM in use to its file cache, not only closed apps': the kernel drops
  it under pressure, and closing the app doesn't free it, the same as page cache. So does
  reclaimable slab charged to no cgroup (`SReclaimable` minus the apps').
- **Process details line:** each process row of an expanded app has a second muted line across
  the whole row: its user (only when not you), "started <time>" and its command line with the
  home folder as `~`, cut off at the window edge; not a tooltip, so same-name processes tell
  apart at a glance (mockup approved, #71). Seb, 2026-11-30.
- **Self-update (mockup approved, #97):** the menu's Version section sits under Theme, as in the
  mockup; patch notes open in an in-app dialog with tabs for the new and the running version.
  SebWatch checks at every start and once a day, with a menu switch (on by default) to turn
  that off, and marks the menu button with a dot when an update is out. An rpm install updates
  with `pkexec dnf install` (no Copr repo) and restarts on its own, like the AppImage. Every
  release ships SHA-256 checksums, and Update refuses a package that doesn't match. Seb,
  2026-11-26 and 2026-11-30.
  Unlike the mockup, the status words ("0.3.0 is out", "Update failed") are in the text colour:
  the accent and red were too faint for text; the accent stays on the dots (review of #106).
- **Menu actions are buttons:** the ☰ menu's actions (Version's, and #70's Network ones) are
  full-width push buttons stacked under their section's status line, the next action framed in
  the accent with a dot; plain menu rows didn't look clickable (variant B of
  scratch/97/buttons). Check for updates stays while an update is out. Seb, 2026-11-30.
- **SebChat changes colours, fonts and frames, not components, shapes or layout:** every
  element has the component, shape, size and layout it has in Breeze Light and Dark (mockup
  approved, #128). The exception is the title bar, deliberately SebChat's own 44 px bar (#98).
- **Windows in 0.3.0 (#64):** Windows 11 and Windows 10 22H2, x64, unsigned (README note on
  SmartScreen); SebWatch's own title bar; Windows Light and Windows Dark replace Breeze Light and
  Dark there, SebChat stays; figures Windows can't give (per-app swap, per-app file cache, memory
  pressure) are hidden, never "n/a"; an own global shortcut; an admin ETW helper for per-app Disk
  and Download/Upload; a VRAM bar for any GPU with at least 1 GB dedicated memory. Seb, 2026-11-30.
- **The window on Windows (mockup approved, #111, `docs/mockups/windows.png`):** apps are grouped
  as services by service name (an svchost hosting several shows "+N services"), Store apps by
  package and desktop apps by process tree (one Chrome; a build started in an app's terminal counts
  under that app). Labels are Compressed memory, Page file and File cache. The Page file bar shows
  only In use and Free, as Windows can't split it by app. Windows Light and Dark keep Breeze's
  components and layout with Windows 11 colours and Segoe UI at 9 pt; the title bar is Windows
  11's (32 px, icon and title at the left, 46 px caption buttons, the menu button first among
  them). The ☰ menu gets a Shortcut section with the full-width buttons; the default shortcut is
  Win+Esc, or Ctrl+Alt+Esc if Windows won't let an app register Win+Esc (checked on TCSBackEnd).
  Seb, 2026-11-30.
- **Windows Light and Dark are Breeze Light and Dark recoloured (#114):** the same saved
  `light` and `dark` choices, named Windows Light and Windows Dark in the menu and drawn in
  Windows 11's colours and Segoe UI 9 pt when the app runs on Windows (`Theme.windows`); System
  follows `AppsUseLightTheme`. Every text is laid out as the system's sans at Breeze's 10 pt
  (small 9 pt) would be, and drawn in Segoe UI inside that room, so every element keeps
  Breeze's position and size. The exception is a run of texts on one line (a row's name and its
  detail, a bar's title and its ⓘ, the Disk page's path, a theme's name and its note, a Disk row's
  name and Scan as admin): the leading text is as wide as its drawn words and what follows starts
  right after them, as far after as in Breeze, so no gap opens (Seb, 2026-11-30); the run's
  container keeps Breeze's size. `windows_lines_up_with_breeze` compares every accessible element
  with Breeze Light in each page (the Disk page also zoomed) at 1000 × 844 and 760 × 480, allows
  only those runs to differ and checks that each leader's words end at its edge and each follower
  keeps Breeze's gap; `sebchat_lines_up_with_breeze` checks Windows Light as it does SebChat. On Windows Dark's light accent, warning and negative
  fills the ink is black. The title bar keeps Breeze's 29 px and buttons until the Windows title
  bar (#121); here it only takes the window's colour.
- **Network traffic per app and per process with a BPF helper (mockup approved, #70):** Download
  and Upload columns after Disk, sortable like the others, per process in expanded apps, from
  `sebwatch-net`, a small helper running as root with only CAP_BPF and CAP_NET_ADMIN that systemd
  starts from its socket when SebWatch connects and that exits a minute after the last
  connection; its BPF programs stay attached (pinned) so new connections are tagged while
  SebWatch is closed. BPF over packet capture (KDE's ksystemstats, nethogs): one map add per
  packet instead of copying every packet and rescanning every process's sockets, and no missed
  short connections. The programs are assembled in Rust against the stable UAPI, so the build
  needs no BPF toolchain. The rpm installs and starts it; without it the columns are hidden
  (there is no user column hiding), and the ☰ menu's Network section offers Enable… (admin
  password) where the helper sits beside the app, and Update to <version> when the one
  answering is older than the app's. Seb, 2026-11-30.
- **Download and Upload keep their widths (#70):** 92 px and 84 px like the other value
  columns; at the default 1000 px window NVIDIA and VRAM scroll sideways into view, and the
  default window size stays. Seb, 2026-11-30.
- **The network helper is enabled from the ☰ menu, not a chip (#70):** a Network section under
  Version, with the helper's status line and one `MenuAction` button (Enable…, Try again or
  Update to <version>) as the last item of the menu; no chip or hint by the search field. Seb,
  2026-11-30.
- **The network helper's protocol is OS-neutral** so Windows' ETW helper (#64) can speak it: on
  each connection the helper writes `sebwatch-net 1 <its version>`, then cumulative byte
  counters, one line each, `group <id> <received> <sent>` and
  `process <pid> <group id> <received> <sent>`, then `end`, and closes; the app turns two answers
  into rates (`crates/core/src/net.rs`) and drops an answer without `end`. A group's id is
  whatever the OS groups an app by (Linux: the cgroup's inode). Seb, 2026-11-30.
- **The bars card is three pages, RAM, GPU and Disk (mockups approved, #96):** a segmented
  control in the card's header switches them, remembered between runs. RAM: the RAM and swap
  bars with more room. GPU: a bar per GPU, the NVIDIA one's dedicated memory and the Intel or
  AMD one's memory per app from DRM fdinfo. Disk: a sunburst of a drive's space by folder,
  centred with clear room above and below; folders under 5% of the centre fold into "Other
  folders"; a click zooms in, the centre ("←") and the path go back out; a drive picker. Each
  drive is scanned off the UI thread, staying on one filesystem; its last scan is saved and shown
  at once with "scanned N ago", and scanned again only on Rescan or when the saved one is over a
  day old, never at every start. The chart is a fixed 270 px rather than as big as the page's
  height allows: SebChat's title bar leaves its page less room in the same window, so a
  height-bound size could never match Breeze's, and the page is never shorter than 270 px. Only
  the width shrinks it, when the window is too narrow for 270 px beside the list's fixed 352 px
  minimum, the same in both themes and at every zoom. Seb, 2026-11-30.
- **Scan as admin (mockup approved, #96):** a small "🔒 Scan as admin" button on the Disk page's
  Other used space row, shown while that space is at least 1% of the drive and the scan wasn't
  already made as admin. A click asks for the admin password with pkexec and rescans the drive
  as root: SebWatch runs itself with `--scan-disk <drive>` under pkexec, which sends its
  progress and then the scan back over a pipe; no daemon, nothing else runs as root. A
  dismissed password prompt changes nothing; a refusal says so. Seb, 2026-11-30.
- **No tutorial or hint text in the UI:** controls must be clear from their design (pointer
  cursor, hover outline, a back arrow), never from a line explaining how to use them. Seb,
  2026-11-30. Tooltips and popups too: a name plus numbers, at most a few short rows, and no
  explanatory sentences; a figure that needs a sentence to make sense needs a better design
  instead (#134). Seb, 2026-11-30.
