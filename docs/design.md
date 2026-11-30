# Design

## Who it is for

One user on a 16 GB laptop (KDE Plasma 6 on Nobara/Fedora, Wayland, Intel iGPU + NVIDIA dGPU,
zswap + large swapfile) who keeps running out of RAM and could never see why: the built-in
monitors' per-app numbers add up to less than half of "used", and background things like
Android emulators never appear.

## Technology

- **Rust + Slint**, as in SebChat's PC app: Slint's winit backend with the femtovg renderer
  and accessibility, far lighter than a web view. On Windows, Slint's software renderer is built
  in too: Slint falls back to it where femtovg finds no OpenGL 2.0 driver (VMs, Remote Desktop,
  the Basic Display driver; #110, #136). A Cargo workspace: `crates/core`
  (`sebwatch-core`, all reading and accounting, no UI dependencies, tested headless) and
  `crates/app` (the `sebwatch` binary and its `ui/*.slint`).
- **One platform seam** (#64, #112): `sebwatch-core` keeps what every platform shares in
  `model.rs` (apps keyed by an opaque `GroupKey`; on Linux the cgroup path) and `accounting.rs`
  (rates, drill-down), and reads the system only through the `Host` trait (`host.rs`). Each
  platform implements it once, `linux::Linux` and `windows::Windows` (apps from the process table
  since #115, other readings still to come), and `host::Native` names this build's, so the app calls it without `dyn` or
  `cfg`. `Labels` (row names) and `Capabilities` (figures the platform has) are plain data the
  window reads instead of asking which OS it runs on. Ending apps, one instance and the global
  shortcut, the light/dark preference, file locations, icon lookup, the local time and the
  network helper's install are the app crate's `platform/` modules: the same modules and
  functions for each OS, `libc`/`zbus` only in Linux's. CI builds, lints and tests on
  `windows-latest` too, and the Linux job lints the Windows build (`scripts/check`).
- **Three themes** drawn in Slint: Breeze Light and Breeze Dark, which reproduce the look of
  the KDE apps beside it (colors, spacing, controls), and one close to SebChat's theme. SebChat
  changes only colours, fonts and frames: every element has Breeze's component, shape, size and
  layout (#128), except the title bar (below). The
  default follows the system's light/dark. Slint does not pick up the desktop's style by
  itself, so the Breeze look is ours to draw and keep close.
  On Windows, Windows Light and Windows Dark take Breeze's place: the same components and
  layout in Windows 11's colours and Segoe UI (approved mockup: `docs/mockups/windows.png`,
  #111), with Windows 11's title bar (#121).
- Charts are custom-painted (a few bars), not a charting library.
- NVIDIA data through NVML loaded at runtime with `libloading`, never by spawning `nvidia-smi`.
  No NVIDIA driver means no NVIDIA section, not an error.
- **Network traffic** comes from `sebwatch-net` (`crates/net`), a privileged helper started by
  a systemd socket, counting bytes per cgroup and per process with BPF (`docs/accounting.md`).
- **Win+Esc on KDE Plasma** opens SebWatch in place of System Monitor (Seb, #12): KGlobalAccel
  launches `sebwatch.desktop`, and System Monitor's own Win+Esc is set to none, given back on
  uninstall (`sebwatch --bind-win-esc`, `--unbind-win-esc`). One SebWatch at a time: it owns
  the D-Bus name `io.github.S_Sebb.SebWatch`, and a second start raises the first one's window
  through a KWin script (Wayland lets no app raise another's window) and exits.
- **SebWatch's own shortcut on Windows** (#120): Win+Esc, or Ctrl+Alt+Esc where Windows or
  another app keeps Win+Esc, a hotkey (`RegisterHotKey`) changed or turned off in the ☰ menu's
  Shortcut section and kept in `%APPDATA%\sebwatch\settings`. One SebWatch at a time there too:
  the first holds the mutex `Local\io.github.S_Sebb.SebWatch` and a message-only window, which
  receives the hotkey and a second start's message to raise the window; the second start lets
  the first take the foreground (`AllowSetForegroundWindow`) and exits. The exe's icon is
  `art/sebwatch.ico`, made from `art/icons` by `art/make-icon.py`.

## Main window

From the top:

The bars card has three pages, RAM, GPU and Disk (#96), switched by a segmented control in its
header (a recessed track with the shown page raised; Left and Right move it from the keyboard);
the page shown is remembered in the settings file. The card is as deep as its tallest page, so
switching moves nothing below it.

1. **RAM page**: the RAM and swap bars, 34 px tall.
   - **RAM bar** that sums to total RAM, read as used, then freed by the kernel on its own, then
     free (#100): the top apps in fixed colors, then other apps, left by closed apps (solid: it
     doesn't free itself), zswap pool, kernel and drivers, file cache (hatched: freed on demand),
     free. Hovering a segment names it.
   - **Swap bar**: how much of each app sits in swap, naming the five biggest by swap.
2. **GPU page**: a bar per GPU. "NVIDIA GPU": each app's dedicated memory (VRAM), naming the
   five biggest, driver and other, free; empty with "GPU asleep" while the GPU sleeps. "Intel
   GPU" (or "AMD"): each app's GPU memory, which an integrated GPU keeps in RAM, so the bar has
   no free part and its total is "… of RAM in use" (a discrete card's: "… in use: … dedicated,
   … shared from RAM"); it names its five biggest apps that have a colour, its biggest always
   among them.
3. **Disk page**: a sunburst of a drive's space by folder. The inner ring is the drive's top
   folders, then "Other folders", "Other used space" (used space no folder scanned holds; its
   row says what on hover) and free; each
   ring further out splits the folder inside it, three rings in all. Folders under 5% of the
   centre (the drive's used space, or the folder zoomed into) fold into one "Other folders" arc
   per parent, with the files directly in it. A folder takes its colour from its top folder,
   lighter on each ring out. Hovering an arc outlines it, names its path and size, and marks its
   top folder's row in the list beside the chart; clicking a folder that holds folders zooms into
   it; zoomed in, the centre shows "←" and the folder and goes back out, and the path beside the
   drive picker has each parent as a link. Beside the chart: the drive picker (each mounted disk
   filesystem of at least 1 GB, with its drive's model and space; the choice is remembered),
   Rescan (Cancel while scanning), "used of total · scanned N min ago" and the first ring as a
   list with sizes and shares. While Other used space is at least 1% of the drive, its row has
   a small "🔒 Scan as admin" button that rescans as root after pkexec's password prompt. A
   drive's last scan is saved and shown at once at the next start; it is scanned off the UI
   thread when it has none or it is a day old, and on Rescan, never on a refresh; a scan with
   none before it shows its progress in the chart's place.
   The chart is 270 px in every theme, centred with clear room above and below; only a window
   too narrow for it beside the list's minimum (352 px) makes it smaller, down to 120 px, and
   then the path beside the picker and long folder names elide first. A centre too small for
   its size shows only "←" (zoomed in), and hovering it names the folder and its size.
4. **App table**: name and icon, RAM in use, swapped out, file cache, CPU (cores), disk,
   download and upload (with the network helper, #70), GPU and VRAM; with an Intel or AMD GPU
   beside the NVIDIA one, GPU is two columns, "Intel" (or
   "AMD") and "NVIDIA" (#10). Sorted by RAM, largest first, by default; clicking a numeric column's header sorts
   by it (the thin chevron marks it, down for largest first) and clicking again reverses. The
   order is remembered in the settings file.
   Ties keep RAM's order. Expanding an app shows its processes and child groups.
   An app has one colour in every bar and on its row (eight series colours).
   A search field above the table (magnifier, "Ctrl+F" hint) filters it by part of an app's
   name or group name, or a whole PID. Ctrl+F focuses it, Escape or its clear button empties it. While it filters, every app found shows (none folded
   into "N more apps") and a chip reads "Filtered: N of M apps · the bars show the whole system";
   the bars and tiles don't change. "Left by closed apps" stays only when the search finds it
   or one of the apps it lists.
5. Headline tiles for CPU, GPU, VRAM and disk to the left of the bars: the value large, its
   unit below (the GPU tile shows the Intel or AMD GPU and the NVIDIA one side by side, a
   graph line each, #10), and the last minute as a line with a light fill along the tile's bottom, under
   the words (tile style T3, #52). All four are the same size, graph or not. From 1400 px wide
   they sit two by two, so the top area is only as tall as the bars and the table gets the rest;
   narrower windows stack them in one column (#58). The top area is as short as the taller of
   the tiles and the bars allows, and the bars share any spare height in equal gaps.

**Cards** (#66). The window is a set of matching cards, drawn like the tiles (Breeze: the view
colour in a 1 px frame with rounded corners; SebChat: the notched pixel frame): the tiles, one
card for the bars and one Apps card holding the search line and the table, clipped to its
corners. Every card keeps a 16 px margin to the window's edge and the tiles' 8 px gap to its
neighbours, and the bars card and the Apps card line up on both sides.

**Title bar** (#98). SebWatch draws its own frame, so the window looks of a piece: Breeze Light and
Dark get a 29 px bar in Breeze's header colour over its separator line, the icon at the left,
"SebWatch <version>" centred and KWin Breeze's round buttons (red under the pointer for close), and
a 1 px outline; Windows Light and Dark get Windows 11's 32 px bar in the window's colour, the icon
and "SebWatch <version>" at the left and 46 × 32 px caption buttons at the right edge (the menu
button first, close red under the pointer), with a 1 px outline and the system's shadow; SebChat gets a 44 px cream bar like SebChat's own (the name in Jersey 10, notched
pixel buttons, a brown base line) and a 3 px brown outline. The menu button sits in the bar, left
of minimise. In SebChat the window casts SebChat's hard drop shadow, 9 px right of and below it;
Breeze has none. The bar behaves as KWin's: dragging it moves the window, a double click maximises
or restores, a right click opens KWin's window menu (Wayland and Windows; winit has none on X11),
and the edges and corners resize (in SebChat the right and bottom ones lie on the shadow, so they
don't cover the scroll bar; in Breeze they are the window's last 4 px). Maximised, by any means,
the window drops its shadow, outline and edges. Without KWin's decoration the window has no KWin
shading or button layout of the user's choosing. `scripts/test-frame` checks it on a kde-emu Plasma
desktop, on Wayland and X11. On Windows the Maximise button is Windows' own maximise button to
its hit test (`WM_NCHITTEST`, `HTMAXBUTTON`, through a subclass of winit's window), so hovering
it and Win+Z open Windows 11's Snap layouts; Windows then sends that button's pointer messages to
the frame, so SebWatch tracks its hover and click itself. The system's shadow round Windows Light
and Dark comes from DWM (the frame extended 1 px into the window), not round SebChat, whose own
shadow lies on the see-through margin. `scripts/test-windows-frame` checks it on TCSBackEnd.

**Selecting, pausing, End and Kill** (#42, #63). A click selects a row (the theme's selection
colour); only its arrow, or Right and Left, Enter and Space, expands it. The selection follows
its row's key across refreshes and searches, and the table keeps its scroll position. A click
on an app's section in a bar selects its row too and scrolls to it, first clearing a search
that hides it and opening the fold it is in; on its selected section, or Escape, deselects it.
Other apps opens the fold; other sections do nothing (#88). With a
row selected, "End <name>" and "Kill <name>" buttons sit beside the search field, sharing the
room up to Pause and ending a long name in an ellipsis (the tooltip has it whole, with the PID
of a process). The row's menu (right click, the menu key or Shift+F10) has the same two, with
Delete and Shift+Delete as their keys. A row with nothing to end (Not attributed, Closed apps,
the "N more apps" fold, another user's processes) shows no buttons, and its menu says why.
Kill asks first, with Cancel focused; End asks first only for a part of the desktop (Plasma,
KWin, the login session). After End the row says "ending…"; 5 s later, if it still runs, it
says "still running" and a strip offers Kill. A failed End or Kill shows a red strip with the
reason. Pause, at the right of the search line, freezes the whole window: SebWatch stops reading
until Resume, a strip says "Paused at HH:MM:SS", and End and Kill still work, an ended row
greyed with "ended" until Resume. What End and Kill do is in `docs/accounting.md`.

**Small windows** (#36). The window is at least 760 × 480 (SebChat's shadow not counted) and
remembers its size, without the shadow, in the settings file (not when maximised or full screen). A
narrow window keeps the name column at 220 px and in view, while the value columns, header and rows
together, scroll sideways under it (a shadow on its edge while scrolled; the scrollbar runs under
the values only). A short one keeps about 8 table rows and scrolls the whole page instead.

It refreshes every 2 s while visible and does nothing while minimised or hidden. On Linux a
minimised or hidden window draws no frames, so no frame means no reading. Windows keeps drawing a
minimised window and the software renderer reports no frames, so there it asks winit every
half second whether the window is shown and not minimised, and each refresh goes by the latest
answer (#136). `scripts/test-windows-renderer` checks the fallback, the pause, startup and the
shadow in a Remote Desktop session on TCSBackEnd: no OpenGL there; startup 0.15–1.9 s with the
failed GL attempt (one start 5.6 s) and 0.12–2.9 s without it, the first start after a copy
6.5–19.6 s either way; SebChat's shadow and transparent margin composite over the wallpaper as on
Linux. A start that fails on Windows shows the error in a message box, as Explorer gives the app
no stderr.
Readings that fail say so rather than showing 0: "unavailable" in a tile, "n/a" in a table
cell, and a KDE-style inline warning above the bars when the figures stop updating, giving the
cause and the time of the reading shown. A system that can't split memory by app shows a plain
message in place of the table (#38).

**Keyboard and screen readers.** Tab goes from the menu button to the tiles, the search field, End,
Kill and Pause, the column headers and the table. The tiles are one Tab stop and the headers
another: the arrows move inside each, and Enter or Space on a header sorts by it. A column header
whose figure needs it has a short note ("incl. kernel memory and zswap" on RAM in use, "1.00 = one
core" on CPU (cores); #41, #134): in the bars' tooltip style on hover, at once when it has the
keyboard focus, and as its accessible description. In the table, Up
and Down move the focus, Home and End go to the ends, Right and Left (or Enter and Space) expand
and fold apps, the fold and Closed apps; the focus follows its row when a refresh reorders the rows
or a search narrows them. A focused row with a tooltip (an app's "Not attributed to processes" row)
grows to show it as a second line. The menu opens with Enter, Space or Down; its items take the
arrows, Enter and Escape. The focused item has Breeze's 1 px accent frame inside it (2 px and
square in SebChat), shown after a key, not after a click. Rows, bar segments, tiles, column
headers, the menu button, the title bar's Minimise, Maximise (Restore) and Close buttons (not Tab
stops, as a system frame's aren't) and the menu's items have accessible roles and names; because
AT-SPI through AccessKit 0.24 carries no text values or expanded state, the values, a tooltip and
"expanded" or "collapsed" are in the description.
`scripts/a11y` checks the AT-SPI tree on a headless KWin.

**Version and updates** (#97). Below Theme, the menu's Version section shows the running version
and how the last check or update went, with Check for updates, Patch notes and a "Check
automatically" switch (on unless turned off; kept in the settings file as `update-check`). With
it on, SebWatch asks GitHub's latest-release API at every start and once a day; a failed
automatic check shows nothing. When a newer release is out, the menu button carries a dot and
the section offers "Update to X.Y.Z". Update depends on how SebWatch was installed: an AppImage
downloads the new AppImage beside itself, checks it, renames it over the running one and
restarts; the rpm downloads the new rpm, checks it and runs `pkexec dnf install -y` on it, then
restarts; a copy from `scripts/install` or a build offers the release page instead. A package
whose SHA-256 doesn't match the release's `SHA256SUMS` is refused and nothing changes. Patch
notes open in a dialog with a tab for the new version and one for the running one, from their
GitHub release bodies. Downloads go through `curl`, so SebWatch carries no TLS library.
The menu's actions are full-width buttons (`MenuAction`, the push buttons' face), the one to
take next framed in the accent with a dot; the Network section (#70) uses the same.

## Footprint

Measured 2026-11-16 on Seb's laptop (i7-11800H, RTX 3070 Laptop GPU on driver 620.70.06,
16 GB, kernel 7.3.4, Nobara) with `scripts/bench`: the release app on a headless KWin
(`kwin_wayland --virtual`), drawing through the NVIDIA GPU via EGL, 60 s visible, then 60 s
minimised; CPU from `/proc/<pid>/stat`, PSS from `/proc/<pid>/smaps_rollup`.

- Visible: about **2.3 % of one core**, **100 to 125 MB PSS**. Minimised: **0.00 %**. The PSS
  of the same binary moves between those figures from run to run with the NVIDIA driver's own
  mappings; the app's heap is about 13 MB of it.
- CPU per refresh is about 28 ms on the reader thread and 16 ms on the UI thread. The reader's
  biggest part is NVML, 19 ms: initialising it, attaching the device (7 ms, the same by index or
  by PCI address) and shutting it down take 11 ms of that, kept so a laptop dGPU can sleep
  between refreshes. Memory takes 4.3 ms, CPU and disk 1.2 ms, the cgroup walk they share 2 ms.
  On the UI thread the frame takes 8 ms; building the table and bars 0.2 ms, so updating rows in
  place instead of rebuilding them saves nothing measurable. One frame is drawn per refresh.
- About 65 MB of the PSS is the GL driver every GL window loads (NVIDIA's EGL libraries and
  device mappings, and Mesa's LLVM, which glvnd loads alongside). Slint's software renderer
  measured 57 MB and 1.9 % visible (#8), but it has no frame notifications, so it kept reading
  while minimised (1.1 %); not used on Linux. On Windows it is only the fallback without OpenGL 2.0,
  and the minimised check there doesn't need frames (#136).
- The optimisation pass in #30 kept what `scripts/bench` showed, run interleaved with main
  (main 2.42 / 2.52 %, after 2.32 / 2.27 %): one cgroup walk per refresh instead of two, and no
  NVML power reading (shown nowhere, 1.2 ms). Measured and dropped as no gain: `lto`,
  `codegen-units = 1` and `strip` (CPU 2.55 / 2.80 %, PSS unchanged; only the file shrank,
  28 to 18 MB) and glibc `arena_max=2` (anonymous memory unchanged). Keeping NVML open between
  refreshes would save about 4 ms more, but on this laptop the dGPU drives the display and never
  suspends, so it can't be shown that the GPU still sleeps with it open; not done.
- An expanded app of thousands of processes (#43), measured with `scripts/bench processes`:
  it reads and shows one refresh, folded and expanded, with an app of 1000 to 8000 sleeping
  processes in a throwaway user scope; CPU of the bench thread, software renderer for the frame.
  Expanded, it was 15 % of one core with 1000 processes and 102 % with 8000: the table made
  and laid out every row's elements each frame, in sight or not. A list view makes only the
  rows in sight, and processes are matched to the last sample by lookup, not by a scan of the
  group: now 3.0 % with 1000, 8.0 % with 4000 and 15 % with 8000, linear. What's left is the
  kernel's `stat` and `smaps_rollup` of each process, about 33 µs each.
  The details line (#71) adds `cmdline` and `status`, measured 2026-11-30 on yanglab16 (a
  loaded 96-core server, so about 180 µs a process before it) by timing `read_sample` over a
  group of 5000 processes: read every refresh, 178 to 214 µs a process (+20 %); read once per
  process and then kept from the last sample while its PID and start time match, 181 µs (+2 %,
  within the noise). `scripts/bench processes` couldn't run there: its `systemd-run --scope`
  fails inside the agents' sandbox.
- The Intel GPU (#10), measured 2026-11-17 with `scripts/bench` on the same laptop: main 2.28 %,
  with it 3.05 / 3.02 % of one core visible, 0.00 % minimised either way. Reading DRM fdinfo
  costs 4.3 ms of CPU per refresh averaged over 30 refreshes (0.2 %): a full search of every
  process's fds is 27 ms, so `drm::Scanner` keeps each process's DRM fds and searches all only
  every 30 s. The rest of the difference is the window drawing the extra column and graph line.
- GPUs on Windows (#118), measured 2026-11-30 on YukaROG (Windows 11, RTX 2060 and Intel UHD,
  534 GPU engine instances) with the `windows_gpu` example, without a window: the first reading
  (DXGI's card list and building the PDH query) takes 126 ms; each later one 8.6 ms wall and
  about 5 ms CPU (mean of 30), and the query keeps 1.8 MB. NVML isn't loaded on Windows.
- **Start time** to the first frame, measured 2026-11-16 (#12) on the same laptop from exec
  to Slint's first drawn frame: warm about **200 to 450 ms**; cold, with the app's files dropped
  from the page cache, about 20 ms more; under memory pressure (`stress-ng --vm` taking all but
  about 1 GB, PSI full about 20 %) **0.5 to 2.6 s**. Most of it is Slint opening the window and
  loading the NVIDIA GL driver (250 ms warm, 1.4 to 2 s under pressure); reading takes 45 ms
  warm and 100 to 300 ms under pressure, and icon lookups about 100 ms. Reading on a thread
  while the window is built gained nothing measurable against that noise; not done. A second
  start only raises the open window, in under 10 ms.
- No fixed targets: best effort, without hurting stability.

Visual changes are shown as a rendered mockup and approved before they are built.

## Not planned

- Recording history or a timeline (decided: live only; the tiles keep only their last minute in
  memory).
- Replacing every feature of a full system monitor (sensors, network per connection, process
  editing). SebWatch explains usage; it is not a general task manager.
