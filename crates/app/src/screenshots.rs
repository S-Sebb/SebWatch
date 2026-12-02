//! The window drawn offscreen by Slint's software renderer, in each theme, with the Android
//! emulator's bar segment hovered and its row expanded, then with the NVIDIA GPU asleep, then
//! sorted by swap both ways, then searched for "k" from the keyboard, then with memory pressure
//! high and the swap popup open, the menu's Version and Network sections in each state and the
//! patch notes, memory as Windows reads it, plus Breeze Light with the menu open, and one of this PC's live reading. Also
//! `bench_refresh`, the window side of `scripts/bench processes`.
//! Nothing shows on the screen. Run with `scripts/screenshots <dir>`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::Key;
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize, Rgb8Pixel};

use i_slint_backend_testing::{AccessibleRole, ElementHandle};

use crate::{
    Hover, L10n, LanguageChoice, MainWindow, NetHelper, Shortcut, Theme, ThemeChoice, UpdateState,
    Updates, WindowFrame,
};

struct Offscreen {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
}

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

struct Shot {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
    width: u32,
    height: u32,
}

impl Shot {
    /// Lets timers (the tooltip's delay) and animations run their course.
    fn wait(&self, time: Duration) {
        self.now.set(self.now.get() + time);
        slint::platform::update_timers_and_animations();
    }

    fn render(&self) -> Vec<Rgb8Pixel> {
        self.wait(Duration::from_millis(50));
        self.window.request_redraw();
        let mut pixels =
            vec![PremultipliedRgbaColor::default(); (self.width * self.height) as usize];
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, self.width as usize);
        });
        // On a plain desktop: the window's shadow is see-through.
        let over = |c: u8, a: u8, desktop: u16| c + ((desktop * (255 - a as u16)) / 255) as u8;
        (pixels.iter())
            .map(|p| {
                Rgb8Pixel::new(
                    over(p.red, p.alpha, 0xc8),
                    over(p.green, p.alpha, 0xcc),
                    over(p.blue, p.alpha, 0xd0),
                )
            })
            .collect()
    }

    fn pointer(&self, x: f32, y: f32, click: bool) {
        let position = LogicalPosition::new(x, y);
        self.window
            .dispatch_event(WindowEvent::PointerMoved { position });
        if click {
            let button = PointerEventButton::Left;
            self.window
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            self.window
                .dispatch_event(WindowEvent::PointerReleased { position, button });
        }
    }

    fn key(&self, text: impl Into<slint::SharedString>, pressed: bool) {
        let text = text.into();
        self.window.dispatch_event(if pressed {
            WindowEvent::KeyPressed { text }
        } else {
            WindowEvent::KeyReleased { text }
        });
    }

    fn tap(&self, text: impl Into<slint::SharedString> + Clone) {
        self.key(text.clone(), true);
        self.key(text, false);
    }

    /// Rests the pointer on `x`, `y` till its tooltip opens: the window with it. Panics should no
    /// tooltip open.
    fn hover(&self, ui: &MainWindow, x: f32, y: f32) -> Vec<Rgb8Pixel> {
        self.pointer(4.0, 4.0, false);
        self.render();
        self.pointer(x, y, false);
        self.wait(Duration::from_millis(800));
        assert!(
            ui.global::<Hover>().get_tip().shown,
            "no tooltip at {x}, {y}"
        );
        self.render()
    }

    fn save(&self, pixels: &[Rgb8Pixel], path: &std::path::Path) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), self.width, self.height);
        encoder.set_color(png::ColorType::Rgb);
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&bytes)
            .unwrap();
    }
}

fn same(p: Rgb8Pixel, colour: slint::Color) -> bool {
    (p.r, p.g, p.b) == (colour.red(), colour.green(), colour.blue())
}

/// The middle of the first run of this colour on the topmost row that has it.
fn find(pixels: &[Rgb8Pixel], width: u32, colour: slint::Color) -> (f32, f32) {
    let i = pixels
        .iter()
        .position(|p| (p.r, p.g, p.b) == (colour.red(), colour.green(), colour.blue()))
        .expect("the colour is on screen");
    let run = pixels[i..]
        .iter()
        .take_while(|p| (p.r, p.g, p.b) == (colour.red(), colour.green(), colour.blue()))
        .count();
    let (x, y) = (i as u32 % width, i as u32 / width);
    (x as f32 + run as f32 / 2.0, y as f32 + 12.0)
}

fn middle(e: &ElementHandle) -> (f32, f32) {
    let (at, size) = (e.absolute_position(), e.size());
    (at.x + size.width / 2.0, at.y + size.height / 2.0)
}

/// The middle of the section of the bar titled `bar` whose label starts with `name`.
fn section(ui: &MainWindow, bar: &str, name: &str) -> (f32, f32) {
    let title = format!("{bar}, ");
    let list = i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_accessible_role(AccessibleRole::List)
        .match_predicate(move |e| e.accessible_label().is_some_and(|l| l.starts_with(&title)))
        .find_first()
        .unwrap_or_else(|| panic!("the {bar} bar"));
    let prefix = name.to_string();
    let item = list
        .query_descendants()
        .match_accessible_role(AccessibleRole::ListItem)
        .match_predicate(move |e| e.accessible_label().is_some_and(|l| l.starts_with(&prefix)))
        .find_first()
        .unwrap_or_else(|| panic!("{name} on the {bar} bar"));
    middle(&item)
}

/// Whether a focus ring (`FocusRing`) crosses pixel rows `top` to `top + height`: a column of
/// the accent colour down their middle.
fn ring_across(
    pixels: &[Rgb8Pixel],
    width: u32,
    accent: slint::Color,
    top: f32,
    height: f32,
) -> bool {
    let rows = top as u32 + 6..(top + height) as u32 - 6;
    (0..width).any(|x| {
        rows.clone()
            .all(|y| same(pixels[(y * width + x) as usize], accent))
    })
}

/// End and Kill on the sample: its processes in a /proc of their own, so selecting one offers
/// End and Kill, and nothing on this PC can be ended.
/// The GPU page's bars and their legends: each bar's top and height, then its legend's top and
/// bottom, the first bar's from the page's top and the rest from its bottom, as the gap between
/// gives way to a short SebChat window (#134). Panics should a legend run past the page.
fn gpu_page(ui: &MainWindow) -> Vec<(String, f32)> {
    let panel = ElementHandle::find_by_accessible_label(ui, "VRAM")
        .find(|e| e.accessible_role() == Some(AccessibleRole::TabPanel))
        .unwrap();
    let (top, height) = (panel.absolute_position().y, panel.size().height);
    let span = |e: &ElementHandle| (e.absolute_position().y - top, e.size().height);
    let bars: Vec<_> = panel
        .query_descendants()
        .match_accessible_role(AccessibleRole::List)
        .find_all();
    let texts: Vec<_> = panel
        .query_descendants()
        .match_accessible_role(AccessibleRole::Text)
        .find_all()
        .iter()
        .map(span)
        .collect();
    let mut out = vec![];
    for (i, bar) in bars.iter().enumerate() {
        let name = bar.accessible_label().unwrap_or_default();
        let name = name.split(',').next().unwrap_or_default().to_string();
        let (y, h) = span(bar);
        let next = bars.get(i + 1).map_or(f32::INFINITY, |b| span(b).0);
        // The legend: the text below the bar, above the next bar's title.
        let legend: Vec<_> = texts
            .iter()
            .filter(|(t, _)| *t >= y + h && *t < next - 24.0)
            .collect();
        let start = legend.iter().map(|(t, _)| *t).fold(f32::INFINITY, f32::min);
        let end = legend.iter().map(|(t, h)| t + h).fold(0.0, f32::max);
        assert!(
            end <= height,
            "{name}'s legend runs {} px past the GPU page",
            end - height
        );
        let from = |at: f32| if i == 0 { at } else { height - at };
        out.extend([
            (format!("{name} bar's top"), from(y)),
            (format!("{name} bar's height"), h),
            (format!("{name} legend's top"), from(start)),
            (format!("{name} legend's bottom"), from(end)),
        ]);
    }
    out
}

fn sample_system() -> crate::ending::System {
    let root = std::env::temp_dir().join(format!("sebwatch-shots-{}", std::process::id()));
    for pid in [4130176, 4130291, 4130195] {
        std::fs::create_dir_all(root.join("proc").join(pid.to_string())).unwrap();
    }
    crate::ending::System {
        cgroup_root: root.join("cgroup"),
        proc_root: root.join("proc"),
        uid: crate::ending::System::new().uid,
    }
}

/// Expands or folds a row by its key, as a click would but without focusing it.
fn toggle(ui: &MainWindow, key: &str) {
    crate::VIEW.with_borrow_mut(|view| {
        view.toggle(key);
        crate::show(ui, view.render());
    });
}

/// Each theme: its choice, whether on Windows, its files' name and the window's size, which in
/// SebChat adds its 9 px shadow (#132).
const THEMES: [(ThemeChoice, bool, &str, u32, u32); 5] = [
    (ThemeChoice::Light, false, "light", 1000, 844),
    (ThemeChoice::Dark, false, "dark", 1000, 844),
    (ThemeChoice::Light, true, "windows-light", 1000, 844),
    (ThemeChoice::Dark, true, "windows-dark", 1000, 844),
    (ThemeChoice::Sebchat, false, "sebchat", 1009, 853),
];

#[test]
#[ignore = "writes PNG files; run through scripts/screenshots"]
fn screenshots() {
    let dir = std::path::PathBuf::from(
        std::env::var("SEBWATCH_SHOTS").expect("SEBWATCH_SHOTS names the output folder"),
    );
    std::fs::create_dir_all(&dir).unwrap();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let now = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Offscreen {
        window: window.clone(),
        now: now.clone(),
    }))
    .unwrap();

    // The same window as seen in each theme, as SebWatch restores it.
    for (choice, windows, name, width, height) in THEMES {
        let ui = MainWindow::new().unwrap();
        crate::i18n::apply_resolved(&ui, LanguageChoice::English, crate::i18n::Language::En);
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        ui.global::<Theme>().set_choice(choice);
        ui.global::<Theme>().set_windows(windows);
        crate::setup(
            &ui,
            crate::sample::snapshot(),
            Default::default(),
            sample_system(),
            |_| {},
            |_| {},
            |_| {},
        );
        let began = crate::sample::clock();
        for reading in crate::sample::minute(crate::sample::snapshot, began) {
            crate::present(&ui, reading);
        }
        ui.show().unwrap();
        let shot = Shot {
            window: window.clone(),
            now: now.clone(),
            width,
            height,
        };
        window.set_size(PhysicalSize::new(shot.width, shot.height));

        ui.invoke_pick(1);
        shot.render();
        let (x, y) = section(&ui, "Memory", "Android emulator");
        shot.save(&shot.hover(&ui, x, y), &dir.join(format!("app-{name}.png")));

        // The RAM bar's leftover.
        let (x, y) = section(&ui, "Memory", "Kernel");
        shot.save(
            &shot.hover(&ui, x, y),
            &dir.join(format!("leftover-bar-{name}.png")),
        );
        // #41: the "RAM in use" header hovered.
        let header = |title: &'static str| {
            let cell = i_slint_backend_testing::ElementQuery::from_root(&ui)
                .match_accessible_role(AccessibleRole::ListItem)
                .match_predicate(move |e| e.accessible_label().as_deref() == Some(title))
                .find_first()
                .expect("the column header");
            let (at, size) = (cell.absolute_position(), cell.size());
            (at.x + size.width / 2.0, at.y + size.height / 2.0)
        };
        let (hx, hy) = header("RAM in use");
        shot.save(
            &shot.hover(&ui, hx, hy),
            &dir.join(format!("about-header-{name}.png")),
        );
        // The swap popup in the narrowest window.
        let drop = ui.global::<WindowFrame>().get_drop() as u32;
        let narrow = Shot {
            window: window.clone(),
            now: now.clone(),
            width: 760 + drop,
            height: shot.height,
        };
        window.set_size(PhysicalSize::new(narrow.width, narrow.height));
        narrow.render();
        let info = ElementHandle::find_by_accessible_label(&ui, "Memory pressure and swap")
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .expect("the ⓘ button");
        let (at, size) = (info.absolute_position(), info.size());
        narrow.pointer(at.x + size.width / 2.0, at.y + size.height / 2.0, true);
        narrow.save(
            &narrow.render(),
            &dir.join(format!("popup-narrow-{name}.png")),
        );
        narrow.tap(Key::Escape);
        narrow.pointer(4.0, 4.0, false);
        window.set_size(PhysicalSize::new(shot.width, shot.height));
        shot.render();
        // An expanded app's "Not attributed to processes" row hovered: its tooltip.
        let leftover = || {
            i_slint_backend_testing::ElementQuery::from_root(&ui)
                .match_accessible_role(AccessibleRole::ListItem)
                .find_all()
                .into_iter()
                .find(|e| {
                    e.accessible_label()
                        .is_some_and(|l| l.starts_with("Not attributed"))
                })
        };
        shot.pointer(4.0, 4.0, false);
        shot.render();
        let toggled = leftover().is_none();
        if toggled {
            toggle(&ui, "Android emulator");
            shot.render();
        }
        let row = leftover().expect("the leftover row");
        let at = row.absolute_position();
        shot.save(
            &shot.hover(&ui, at.x + 300.0, at.y + 10.0),
            &dir.join(format!("leftover-row-{name}.png")),
        );
        shot.pointer(4.0, 4.0, false);
        if toggled {
            toggle(&ui, "Android emulator");
        }

        // Left by closed apps hovered, and its row expanded in a window tall enough for the whole
        // table.
        toggle(&ui, "Android emulator");
        toggle(&ui, "\u{0}closed");
        window.set_size(PhysicalSize::new(shot.width, 1300));
        let tall = Shot {
            window: window.clone(),
            now: now.clone(),
            width: shot.width,
            height: 1300,
        };
        tall.render();
        let (x, y) = section(&ui, "Memory", "Left by closed apps");
        tall.save(
            &tall.hover(&ui, x, y),
            &dir.join(format!("closed-{name}.png")),
        );
        window.set_size(PhysicalSize::new(shot.width, shot.height));
        toggle(&ui, "\u{0}closed");
        toggle(&ui, "Android emulator");

        shot.pointer(4.0, 4.0, false);
        let later = began + Duration::from_secs(60);
        for reading in crate::sample::minute(crate::sample::asleep, later) {
            crate::present(&ui, reading);
        }
        shot.save(&shot.render(), &dir.join(format!("app-{name}-asleep.png")));

        // #38: readings that failed. The NVIDIA driver silent and no io.stat; then three failed
        // refreshes in a row; then a system that can't split memory by app.
        crate::present(&ui, crate::sample::unavailable());
        shot.save(&shot.render(), &dir.join(format!("unavailable-{name}.png")));
        crate::present(&ui, crate::sample::snapshot());
        let error = "cannot read /sys/fs/cgroup/user.slice/memory.stat: No such file or directory";
        for _ in 0..3 {
            crate::VIEW.with_borrow_mut(|view| {
                view.set_shown_at("09:12:30");
                crate::show(&ui, view.failed(error.into()))
            });
        }
        shot.save(&shot.render(), &dir.join(format!("stale-{name}.png")));
        crate::present(&ui, crate::sample::unsplit());
        shot.save(&shot.render(), &dir.join(format!("unaccounted-{name}.png")));

        // #70: no network helper: Download and Upload hidden.
        crate::VIEW.with_borrow_mut(|view| view.deselect());
        crate::present(&ui, no_net());
        shot.save(&shot.render(), &dir.join(format!("no-net-{name}.png")));

        // #98: Close under the pointer, then the window maximised: no shadow, outline or edges.
        crate::present(&ui, crate::sample::snapshot());
        let frame = ui.global::<WindowFrame>();
        let close = match choice {
            ThemeChoice::Sebchat => (
                shot.width as f32 - frame.get_drop() - 3.0 - 8.0 - 17.0,
                23.0,
            ),
            _ => (shot.width as f32 - 1.0 - 4.0 - 12.0, 16.0),
        };
        shot.pointer(close.0, close.1, false);
        shot.save(&shot.render(), &dir.join(format!("close-hover-{name}.png")));
        shot.pointer(500.0, 500.0, false);
        frame.set_maximized(true);
        shot.save(&shot.render(), &dir.join(format!("maximised-{name}.png")));

        // #36: the narrowest and the shortest window, the minimum size, and the minimum at 2x,
        // each with SebChat's shadow beside it, so the window as seen has that size; and a window
        // maximised on a 1920×1080 screen, where the legends wrap least.
        for (size, width, height, scale_factor) in [
            ("full", 1920, 1040, 1.0),
            ("narrow", 760, 844, 1.0),
            ("short", 1000, 480, 1.0),
            ("min", 760, 480, 1.0),
            ("min-2x", 1520, 960, 2.0),
        ] {
            window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            frame.set_maximized(size == "full");
            let drop = (frame.get_drop() * scale_factor) as u32;
            let (width, height) = (width + drop, height + drop);
            window.set_size(PhysicalSize::new(width, height));
            // Icons for the new scale, as the next reading would load them.
            crate::present(&ui, crate::sample::snapshot());
            let small = Shot {
                window: window.clone(),
                now: now.clone(),
                width,
                height,
            };
            small.save(&small.render(), &dir.join(format!("{size}-{name}.png")));
            // The table scrolled sideways (header and rows together), the short page scrolled
            // down to the table; then back.
            let (x, y, delta_x, delta_y) = match size {
                "narrow" => (300.0, 700.0, -300.0, 0.0),
                "short" => (300.0, 200.0, 0.0, -1000.0),
                _ => continue,
            };
            let scroll = |delta_x: f32, delta_y: f32| {
                let position = LogicalPosition::new(x, y);
                window.dispatch_event(WindowEvent::PointerScrolled {
                    position,
                    delta_x,
                    delta_y,
                });
                window.dispatch_event(WindowEvent::PointerExited);
            };
            scroll(delta_x, delta_y);
            small.save(
                &small.render(),
                &dir.join(format!("{size}-scrolled-{name}.png")),
            );
            scroll(-delta_x, -delta_y);
        }
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        window.set_size(PhysicalSize::new(shot.width, shot.height));

        // Sorted by swap, largest first, then smallest first.
        crate::present(&ui, crate::sample::snapshot());
        toggle(&ui, "Android emulator");
        ui.invoke_sort_clicked(1);
        shot.save(&shot.render(), &dir.join(format!("sort-swap-{name}.png")));
        ui.invoke_sort_clicked(1);
        shot.save(
            &shot.render(),
            &dir.join(format!("sort-swap-up-{name}.png")),
        );
        ui.invoke_sort_clicked(0);

        // Ctrl+F, then "k": five apps, three of them from the fold. Escape clears it. The swap
        // popup, closed after a click, left the focus nowhere; Ctrl+F needs it in the window.
        shot.tap(Key::Tab);
        shot.key(Key::Control, true);
        shot.tap("f");
        shot.key(Key::Control, false);
        shot.tap("k");
        assert_eq!(ui.get_search(), "k");
        shot.save(&shot.render(), &dir.join(format!("search-{name}.png")));
        shot.tap(Key::Escape);
        assert_eq!(ui.get_search(), "");
        assert_eq!(ui.get_filtered(), "");

        // KWin found, the pointer on its Intel cell: "n/a" and the tooltip saying why.
        shot.key(Key::Control, true);
        shot.tap("f");
        shot.key(Key::Control, false);
        for c in ["k", "w", "i", "n"] {
            shot.tap(c);
        }
        crate::present(&ui, crate::sample::snapshot());
        let kwin = ui.get_rows().row_data(0).unwrap();
        assert_eq!((kwin.name.as_str(), kwin.igpu.as_str()), ("KWin", "n/a"));
        let colour = ui
            .global::<Theme>()
            .get_series()
            .row_data(kwin.series as usize)
            .unwrap();
        let pixels = shot.render();
        let swatch = (0..pixels.len())
            .rev()
            .find(|&i| i as u32 % shot.width < 60 && same(pixels[i], colour))
            .expect("KWin's swatch");
        let pixels = shot.hover(&ui, header("Intel").0, (swatch as u32 / shot.width) as f32);
        shot.save(&pixels, &dir.join(format!("igpu-na-{name}.png")));
        shot.pointer(4.0, 4.0, false);
        shot.tap(Key::Escape);
        assert_eq!(ui.get_search(), "");

        // #96: the GPU page, then the Disk page with a folder hovered, zoomed into it, and (in
        // Breeze Light) a drive's first scan running.
        shot.pointer(4.0, 4.0, false);
        ui.set_page(1);
        shot.save(&shot.render(), &dir.join(format!("page-gpu-{name}.png")));
        // 140 GB in folders this account can't open: Scan as admin shows.
        let (mut mount, mut scan) = crate::disk::tests::sample();
        (mount.used, scan.used) = (552 << 30, 552 << 30);
        crate::DISK.set(Default::default());
        crate::DISK.with_borrow_mut(|d| {
            d.set_drives(vec![mount.clone()]);
            d.add("/".into(), scan);
        });
        crate::setup_pages(&ui, 2, vec![mount.clone()], None, |_| {});
        shot.render();
        let chart = ElementHandle::find_by_accessible_label(&ui, "Disk space by folder")
            .next()
            .expect("the sunburst");
        let (at, size) = (chart.absolute_position(), chart.size());
        let side = size.width;
        // The same chart, and the same column beside it, in every theme.
        assert_eq!(side, 270.0, "the sunburst's size in {name}");
        let top = at.y + (size.height - side) / 2.0;
        // The second ring, a little clockwise from the top: /home/tony.
        let (angle, radius) = (0.3f32, side * 0.39);
        shot.pointer(
            at.x + side / 2.0 + radius * angle.sin(),
            top + side / 2.0 - radius * angle.cos(),
            false,
        );
        shot.wait(Duration::from_millis(100));
        shot.save(&shot.render(), &dir.join(format!("page-disk-{name}.png")));
        shot.pointer(
            at.x + side / 2.0 + radius * angle.sin(),
            top + side / 2.0 - radius * angle.cos(),
            true,
        );
        // Over the first ring of the zoomed-in folder.
        shot.pointer(at.x + side / 2.0 + side * 0.2, top + side / 2.0, false);
        shot.save(
            &shot.render(),
            &dir.join(format!("page-disk-zoomed-{name}.png")),
        );
        // #134: the GPU and Disk pages in short windows, as `short-*` shows the RAM page.
        ui.invoke_disk_crumb(0);
        shot.pointer(4.0, 4.0, false);
        let drop = ui.global::<WindowFrame>().get_drop() as u32;
        for width in [1000, 760, 1600] {
            let small = Shot {
                window: window.clone(),
                now: now.clone(),
                width: width + drop,
                height: 480 + drop,
            };
            window.set_size(PhysicalSize::new(small.width, small.height));
            for (page, label) in [(1, "gpu"), (2, "disk")] {
                ui.set_page(page);
                crate::show_disk(&ui);
                small.save(
                    &small.render(),
                    &dir.join(format!("short-{label}-{width}-{name}.png")),
                );
            }
        }
        window.set_size(PhysicalSize::new(shot.width, shot.height));
        ui.set_page(2);
        shot.render();
        if name == "light" {
            // Back out, over the Other used space row: what it holds.
            ui.invoke_disk_crumb(0);
            shot.render();
            let admin = ElementHandle::find_by_accessible_label(&ui, "Scan as admin")
                .next()
                .expect("Scan as admin on the Other used space row");
            let (at, size) = (admin.absolute_position(), admin.size());
            shot.pointer(at.x - 30.0, at.y + size.height / 2.0, false);
            shot.wait(Duration::from_millis(1200));
            shot.save(&shot.render(), &dir.join("page-disk-admin-light.png"));
            // A click on the button is the button's, not its row's.
            let asked = Rc::new(Cell::new(false));
            ui.on_scan_as_admin({
                let asked = asked.clone();
                move || asked.set(true)
            });
            let (x, y) = (at.x + size.width / 2.0, at.y + size.height / 2.0);
            shot.pointer(x, y, true);
            assert!(asked.get(), "a click on Scan as admin reaches it");
            crate::DISK.set(Default::default());
            crate::DISK.with_borrow_mut(|d| {
                d.set_drives(vec![mount]);
                d.start(crate::disk::Ask::IfOld, std::time::SystemTime::now());
            });
            crate::show_disk(&ui);
            shot.save(&shot.render(), &dir.join("page-disk-scanning-light.png"));
        }
        shot.pointer(4.0, 4.0, false);
        ui.set_page(0);

        if name == "light" {
            // The menu button, left of the title bar's three 24 px buttons.
            shot.pointer(1000.0 - 110.0, 15.0, true);
            shot.save(&shot.render(), &dir.join("app-light-menu.png"));
        }

        // #97: the menu's Version section in each state, then the patch notes.
        let updates = ui.global::<Updates>();
        updates.set_running("0.2.1".into());
        // The menu button's middle, wherever the title bar puts it in this theme.
        let button = ElementHandle::find_by_accessible_label(&ui, "Menu")
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .expect("the menu button");
        let (at, size) = (button.absolute_position(), button.size());
        let menu = (at.x + size.width / 2.0, at.y + size.height / 2.0);
        // The first click after the shots above doesn't reach the button: open and close it once.
        shot.pointer(menu.0, menu.1, true);
        shot.tap(Key::Escape);
        for (file, state, latest, status, detail, progress, source) in [
            (
                "uptodate",
                UpdateState::Current,
                "",
                "Up to date",
                "",
                -1.0,
                false,
            ),
            (
                "available",
                UpdateState::Available,
                "0.3.0",
                "0.3.0 is out",
                "",
                -1.0,
                false,
            ),
            (
                "updating",
                UpdateState::Updating,
                "0.3.0",
                "42%",
                "",
                0.42,
                false,
            ),
            (
                "password",
                UpdateState::Updating,
                "0.3.0",
                "",
                "Waiting for your password…",
                -1.0,
                false,
            ),
            (
                "failed",
                UpdateState::Failed,
                "0.3.0",
                "Update failed",
                "The download didn't match its checksum, so nothing was changed.",
                -1.0,
                false,
            ),
            (
                "source",
                UpdateState::Available,
                "0.3.0",
                "0.3.0 is out",
                "",
                -1.0,
                true,
            ),
        ] {
            updates.set_state(state);
            updates.set_latest(latest.into());
            updates.set_status(status.into());
            updates.set_detail(detail.into());
            updates.set_progress(progress);
            updates.set_from_source(source);
            shot.pointer(menu.0, menu.1, true);
            shot.save(
                &shot.render(),
                &dir.join(format!("version-{file}-{name}.png")),
            );
            shot.tap(Key::Escape);
        }
        // #70: the menu's Network section in each state, SebWatch 0.3.0 up to date.
        let helper = ui.global::<NetHelper>();
        updates.set_running("0.3.0".into());
        updates.set_state(UpdateState::Current);
        updates.set_latest("".into());
        updates.set_status("Up to date".into());
        updates.set_detail("".into());
        updates.set_from_source(false);
        helper.set_bundled("0.3.0".into());
        let with_helper = |version: &str| {
            let mut s = crate::sample::snapshot();
            s.net = Some(version.into());
            s
        };
        for (file, snapshot, enabling, error) in [
            ("missing", no_net(), false, ""),
            ("enabling", no_net(), true, ""),
            ("failed", no_net(), false, "Not authorised"),
            ("outdated", with_helper("0.2.1"), false, ""),
            ("running", with_helper("0.3.0"), false, ""),
        ] {
            crate::present(&ui, snapshot);
            helper.set_enabling(enabling);
            helper.set_error(error.into());
            shot.pointer(menu.0, menu.1, true);
            shot.save(
                &shot.render(),
                &dir.join(format!("network-{file}-{name}.png")),
            );
            shot.tap(Key::Escape);
        }
        helper.set_bundled("".into());
        crate::present(&ui, crate::sample::snapshot());
        // #120, #182: the Shortcut section: the keys, recording new ones, keys taken, and
        // non-KDE Linux's muted note.
        let shortcut = ui.global::<Shortcut>();
        shortcut.set_shown(true);
        shortcut.set_keys("Win+Esc".into());
        for (file, recording, held, error, unavailable) in [
            ("normal", false, "", "", ""),
            ("recording", true, "Ctrl+Alt+…", "", ""),
            (
                "taken",
                false,
                "",
                "Ctrl+Shift+Esc is taken by another app.",
                "",
            ),
            (
                "unavailable",
                false,
                "",
                "",
                "Global shortcuts require KDE Plasma.",
            ),
        ] {
            shortcut.set_unavailable(unavailable.into());
            shot.pointer(menu.0, menu.1, true);
            shortcut.set_recording(recording);
            shortcut.set_held(held.into());
            shortcut.set_error(error.into());
            shot.save(
                &shot.render(),
                &dir.join(format!("shortcut-{file}-{name}.png")),
            );
            // Escape while recording would only stop it.
            shortcut.set_recording(false);
            shot.tap(Key::Escape);
        }
        shortcut.set_shown(false);
        shortcut.set_unavailable("".into());
        shortcut.set_error("".into());
        updates.set_running("0.2.1".into());

        updates.set_state(UpdateState::Available);
        updates.set_latest("0.3.0".into());
        updates.set_from_source(false);
        updates.set_new_notes(crate::version::lines(
            "## New\n\n- **SebWatch keeps itself up to date.** The menu shows the running version, \
             checks for a new one at launch and once a day, and installs it with one click.\n\
             - Patch notes for the new and the running version, right in the menu.\n\n\
             ## Improved\n\n- The title bar matches the theme.\n\n\
             ## Fixes\n\n- The RAM bar no longer flickers when an app starts.\n",
        ));
        updates.set_running_notes(crate::version::lines(
            "## Fixes\n\n- Swap is counted once.\n",
        ));
        updates.set_notes_open(true);
        let pixels = shot.render();
        let open = |tab: &str| {
            ElementHandle::find_by_accessible_label(&ui, tab)
                .find(|e| e.accessible_role() == Some(AccessibleRole::Tab))
                .unwrap_or_else(|| panic!("the {tab} tab"))
                .accessible_checked()
                == Some(true)
        };
        assert!(open("0.3.0 · new"), "the new release's notes");
        shot.save(&pixels, &dir.join(format!("version-notes-{name}.png")));
        shot.tap(Key::RightArrow);
        let pixels = shot.render();
        assert!(open("0.2.1 · running"), "the running version's notes");
        shot.save(
            &pixels,
            &dir.join(format!("version-notes-running-{name}.png")),
        );
        shot.tap(Key::Escape);
        assert!(!updates.get_notes_open());
        updates.set_latest("".into());
        updates.set_state(UpdateState::Idle);
        ui.hide().unwrap();
    }

    // The keyboard focus, reached by Tab (menu button, swap popup's button, tiles, search field,
    // header, table): the swap popup, the tiles and the header with their tooltips open at once,
    // the Android emulator's row, its leftover row with the tooltip, the search field, then the
    // menu.
    for (choice, windows, name, width, height) in THEMES {
        let ui = MainWindow::new().unwrap();
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        ui.global::<Theme>().set_choice(choice);
        ui.global::<Theme>().set_windows(windows);
        crate::setup(
            &ui,
            crate::sample::snapshot(),
            Default::default(),
            sample_system(),
            |_| {},
            |_| {},
            |_| {},
        );
        // The tiles' graphs as in the shots above.
        for reading in crate::sample::minute(crate::sample::snapshot, crate::sample::clock()) {
            crate::present(&ui, reading);
        }
        ui.show().unwrap();
        let shot = Shot {
            window: window.clone(),
            now: now.clone(),
            width,
            height,
        };
        window.set_size(PhysicalSize::new(shot.width, shot.height));
        // #11: memory pressure high, the popup opened from the chip, the third Tab stop (after
        // the menu button and the ⓘ button), with Space; Escape closes it.
        let mut tight = crate::sample::snapshot();
        tight.pressure = Some(18.0);
        crate::present(&ui, tight);
        for _ in 0..3 {
            shot.tap(Key::Tab);
        }
        shot.tap(" ");
        shot.save(&shot.render(), &dir.join(format!("pressure-{name}.png")));
        shot.tap(Key::Escape);
        crate::present(&ui, crate::sample::snapshot());
        ui.invoke_pick(1);
        // Escape gave the focus back to the ⓘ button; Enter opens it.
        shot.tap(Key::Return);
        shot.save(&shot.render(), &dir.join(format!("focus-popup-{name}.png")));
        shot.tap(Key::Escape);
        // #116: Windows' figures (this build's labels): no Swapped out or File cache columns,
        // the page file's use, and the popup with the commit charge.
        crate::present(&ui, crate::sample::windows());
        shot.tap(Key::Return);
        shot.save(&shot.render(), &dir.join(format!("windows-{name}.png")));
        shot.tap(Key::Escape);
        crate::present(&ui, crate::sample::snapshot());
        // On to the tiles.
        shot.tap(Key::Tab);
        shot.save(&shot.render(), &dir.join(format!("focus-tile-{name}.png")));
        // The last tile, Disk.
        shot.tap(Key::End);
        shot.save(
            &shot.render(),
            &dir.join(format!("focus-tile-disk-{name}.png")),
        );
        // Past the search field, End, Kill and Pause to the headers.
        for _ in 0..5 {
            shot.tap(Key::Tab);
        }
        // Left/Right to Disk, the fifth figure; Enter sorts by it.
        for _ in 0..5 {
            shot.tap(Key::RightArrow);
        }
        shot.save(
            &shot.render(),
            &dir.join(format!("focus-header-{name}.png")),
        );
        shot.tap(Key::RightArrow);
        shot.save(
            &shot.render(),
            &dir.join(format!("focus-header-intel-{name}.png")),
        );
        // #56: in the narrowest window, End scrolls VRAM in from the right; Home, then Right,
        // brings RAM in use back out from under the fixed name column.
        // The narrowest window: 760 px as seen, more with SebChat's outline and shadow.
        window.set_size(PhysicalSize::new(width - 240, height));
        let narrow = Shot {
            window: window.clone(),
            now: now.clone(),
            width: width - 240,
            height,
        };
        narrow.tap(Key::End);
        narrow.save(
            &narrow.render(),
            &dir.join(format!("focus-header-narrow-end-{name}.png")),
        );
        narrow.tap(Key::Home);
        narrow.tap(Key::RightArrow);
        narrow.save(
            &narrow.render(),
            &dir.join(format!("focus-header-narrow-ram-{name}.png")),
        );
        window.set_size(PhysicalSize::new(shot.width, shot.height));
        for _ in 0..5 {
            shot.tap(Key::RightArrow);
        }
        shot.tap(Key::LeftArrow);
        shot.tap(Key::Return);
        assert_eq!(ui.get_sort_column(), 4);
        ui.invoke_sort_clicked(0);
        shot.tap(Key::Tab);
        shot.save(&shot.render(), &dir.join(format!("focus-row-{name}.png")));
        // Down from Claude agents, past Android emulator's four processes, to its leftover row.
        toggle(&ui, "Android emulator");
        for _ in 0..5 {
            shot.tap(Key::DownArrow);
        }
        let current = ui.get_rows().row_data(ui.get_current() as usize).unwrap();
        assert!(
            current.name.starts_with("Not attributed"),
            "{}",
            current.name
        );
        let pixels = shot.render();
        shot.save(&pixels, &dir.join(format!("focus-leftover-{name}.png")));
        // #155: its explanation opens as the hover tooltip's card by it, over the rows around it,
        // and no row of the table is drawn over another.
        let items = i_slint_backend_testing::ElementQuery::from_root(&ui)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all();
        let row = (items.iter())
            .find(|e| {
                e.accessible_label()
                    .is_some_and(|l| l.starts_with("Not attributed"))
            })
            .expect("the leftover row");
        let (at, size) = (row.absolute_position(), row.size());
        let mut rows: Vec<_> = (items.iter())
            .filter(|e| e.absolute_position().x == at.x && e.size().width == size.width)
            .map(|e| (e.absolute_position().y, e.size().height))
            .collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        for pair in rows.windows(2) {
            assert!(
                pair[0].0 + pair[0].1 <= pair[1].0,
                "{name}: rows {pair:?} overlap"
            );
        }
        // Above the row where the window ends below it.
        let popup = |top: f32| {
            pixels[top as usize * width as usize..][..40 * width as usize]
                .iter()
                .filter(|&&p| same(p, ui.global::<Theme>().get_popup()))
                .count()
        };
        assert!(
            popup(at.y + size.height) > 2000 || popup(at.y - 40.0) > 2000,
            "{name}: no explanation by the focused row"
        );
        // Back past the headers, Pause, Kill and End.
        for _ in 0..5 {
            shot.tap(Key::Backtab);
        }
        if name == "light" {
            shot.save(&shot.render(), &dir.join("focus-search-light.png"));
        }
        let button = ElementHandle::find_by_accessible_label(&ui, "Menu")
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .expect("the menu button");
        // The menu opened by a click on its button, then Home to its first item, System: never
        // the checked one here. The menu, a popup, isn't among the window's elements: System is
        // its first item, below the Theme heading (24 px) and the menu's 4 px padding, the menu
        // 2 px below the button (8 px in SebChat).
        let (x, y) = middle(&button);
        shot.pointer(x, y, true);
        shot.pointer(4.0, 4.0, false);
        shot.tap(Key::Home);
        let pixels = shot.render();
        let gap = if choice == ThemeChoice::Sebchat {
            8.0
        } else {
            2.0
        };
        let top = button.absolute_position().y + button.size().height + gap + 4.0 + 24.0;
        let accent = ui.global::<Theme>().get_accent();
        shot.save(&pixels, &dir.join(format!("focus-menu-{name}.png")));
        assert!(
            ring_across(&pixels, shot.width, accent, top, 26.0),
            "System focused"
        );
        ui.hide().unwrap();
    }

    // #42 and #63: the qemu process selected, with End and Kill beside the search field; its
    // menu from the menu key; Kill asked from Shift+Delete; End's strip 5 s on; the app selected
    // in a narrow window; then paused, with netsimd ended. Nothing is ended or killed.
    for (choice, windows, name, width, height) in THEMES {
        let ui = MainWindow::new().unwrap();
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        ui.global::<Theme>().set_choice(choice);
        ui.global::<Theme>().set_windows(windows);
        crate::setup(
            &ui,
            crate::sample::snapshot(),
            Default::default(),
            sample_system(),
            |_| {},
            |_| {},
            |_| {},
        );
        ui.show().unwrap();
        let shot = Shot {
            window: window.clone(),
            now: now.clone(),
            width,
            height,
        };
        window.set_size(PhysicalSize::new(shot.width, shot.height));
        toggle(&ui, "Android emulator");
        ui.invoke_pick(2);
        assert!(ui.get_can_end());
        assert_eq!(ui.get_end_full(), "qemu-system-x86_64 (4130176)");
        shot.save(
            &shot.render(),
            &dir.join(format!("select-process-{name}.png")),
        );
        // The rows are the last Tab stop: one Backtab reaches them, however many stops come first.
        shot.tap(Key::Backtab);
        shot.tap(Key::Menu);
        shot.save(&shot.render(), &dir.join(format!("select-menu-{name}.png")));
        shot.tap(Key::Escape);
        shot.key(Key::Shift, true);
        shot.tap(Key::Delete);
        shot.key(Key::Shift, false);
        shot.save(
            &shot.render(),
            &dir.join(format!("kill-confirm-{name}.png")),
        );
        let question = format!("Kill {}?", ui.get_end_full());
        let asked = || ElementHandle::find_by_accessible_label(&ui, &question).count();
        assert!(asked() > 0, "Shift+Delete asks to kill");
        shot.tap(Key::Escape);

        // #119: a row End can stop but Kill can't (a Windows service): its reason in the menu,
        // no Kill button, and Shift+Delete asks nothing. Set once the menu is open: the key
        // that opens it offers the row again.
        shot.tap(Key::Menu);
        ui.set_kill_refused("Another user's".into());
        shot.save(
            &shot.render(),
            &dir.join(format!("kill-refused-menu-{name}.png")),
        );
        shot.tap(Key::Escape);
        shot.key(Key::Shift, true);
        shot.tap(Key::Delete);
        shot.key(Key::Shift, false);
        shot.render();
        assert_eq!(asked(), 0, "Shift+Delete asked to kill");
        ui.set_kill_refused("".into());

        // The leftover row: no buttons.
        ui.invoke_pick(6);
        assert!(!ui.get_can_end());
        assert_eq!(
            ui.get_nothing(),
            "Nothing to end: no process owns this memory."
        );

        ui.invoke_pick(1);
        ui.set_strip_key(ui.get_rows().row_data(1).unwrap().key);
        ui.set_strip("Still running 5 s after End.".into());
        ui.set_strip_error(false);
        crate::VIEW.with_borrow_mut(|view| {
            view.note(
                &crate::model::RowId::App("Android emulator".into()),
                crate::model::Note::Running,
            );
            crate::show(&ui, view.render());
        });
        assert_eq!(ui.get_strip(), "Still running 5 s after End.");
        shot.save(
            &shot.render(),
            &dir.join(format!("still-running-{name}.png")),
        );

        window.set_size(PhysicalSize::new(width - 240, shot.height));
        let narrow = Shot {
            window: window.clone(),
            now: now.clone(),
            width: width - 240,
            height: shot.height,
        };
        narrow.save(
            &narrow.render(),
            &dir.join(format!("select-narrow-{name}.png")),
        );
        window.set_size(PhysicalSize::new(shot.width, shot.height));

        crate::VIEW.with_borrow_mut(|view| {
            view.note(
                &crate::model::RowId::App("Android emulator".into()),
                crate::model::Note::Ending,
            );
            let netsimd = crate::model::RowId::Process {
                app: "Android emulator".into(),
                name: "netsimd".into(),
                pid: "4130291".into(),
            };
            view.note(&netsimd, crate::model::Note::Ended);
        });
        crate::VIEW.with_borrow_mut(|view| view.set_shown_at("09:12:30"));
        ui.invoke_pause_clicked();
        assert!(ui.get_paused());
        shot.save(&shot.render(), &dir.join(format!("paused-{name}.png")));
        ui.hide().unwrap();
    }

    // This PC's own reading through sebwatch-core, twice so CPU and disk have rates, with the
    // biggest app expanded into its processes.
    let mut reader = crate::live::Reader::new();
    let interval = Duration::from_secs(1);
    let ui = MainWindow::new().unwrap();
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.global::<Theme>().set_choice(ThemeChoice::Light);
    crate::setup(
        &ui,
        reader.read(interval, &Default::default()).unwrap(),
        Default::default(),
        crate::ending::System::new(),
        |_| {},
        |_| {},
        |_| {},
    );
    ui.invoke_pick(0);
    let biggest = crate::VIEW.with_borrow(|view| view.selected()).unwrap().key;
    std::thread::sleep(interval);
    let expanded = [biggest.expand_key().unwrap().to_string()].into();
    crate::present(&ui, reader.read(interval, &expanded).unwrap());
    ui.show().unwrap();
    let shot = Shot {
        window: window.clone(),
        now: now.clone(),
        width: 1000,
        height: 844,
    };
    window.set_size(PhysicalSize::new(shot.width, shot.height));
    shot.save(&shot.render(), &dir.join("live-light.png"));
}

/// The sample in Breeze Dark, 1000 by 844, for the tests that run by default; each test runs on
/// a thread of its own, so each sets the platform.
fn sample_window() -> (Shot, MainWindow) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let now = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Offscreen {
        window: window.clone(),
        now: now.clone(),
    }))
    .unwrap();
    let shot = Shot {
        window: window.clone(),
        now,
        width: 1000,
        height: 844,
    };
    let ui = MainWindow::new().unwrap();
    crate::i18n::apply_resolved(&ui, LanguageChoice::English, crate::i18n::Language::En);
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.global::<Theme>().set_choice(ThemeChoice::Dark);
    crate::setup(
        &ui,
        crate::sample::snapshot(),
        Default::default(),
        sample_system(),
        |_| {},
        |_| {},
        |_| {},
    );
    ui.show().unwrap();
    window.set_size(PhysicalSize::new(shot.width, shot.height));
    (shot, ui)
}

/// #86: a bar segment's hover ring and tooltip stay while the pointer rests on it through
/// refreshes, and (#134) while it moves over it; the tooltip takes no click from it. #88: a
/// click on it selects its app's row, scrolled into view.
#[test]
fn bar_section_hover_and_click() {
    let (shot, ui) = sample_window();
    let theme = ui.global::<Theme>();
    let android = theme.get_series().row_data(1).unwrap();
    let (x, y) = find(&shot.render(), shot.width, android);
    shot.pointer(x, y, false);
    shot.wait(Duration::from_millis(800));
    // The ring's top edge, 3 px above the bar (`find` gives a point 12 px below its top), and
    // the tooltip's box below the bar.
    let ring = |pixels: &[Rgb8Pixel], x: f32| {
        same(
            pixels[((y - 15.0) as u32 * shot.width + x as u32) as usize],
            theme.get_fg(),
        )
    };
    let hovered = |pixels: &[Rgb8Pixel]| {
        let tip = pixels[(y as u32 + 20) as usize * shot.width as usize..]
            [..100 * shot.width as usize]
            .iter()
            .filter(|&&p| same(p, theme.get_popup()))
            .count();
        (ring(pixels, x), tip > 100)
    };
    let first = shot.render();
    assert_eq!(hovered(&first), (true, true), "hovered");
    // Readings whose sizes change, so every segment's data changes too.
    let readings = crate::sample::minute(crate::sample::snapshot, Instant::now());
    for (i, reading) in readings.into_iter().take(3).enumerate() {
        crate::present(&ui, reading);
        assert_eq!(hovered(&shot.render()), (true, true), "after refresh {i}");
    }
    // Drawn over the window, not a popup that takes the pointer: a move over the section keeps
    // it, and the first click with it open selects the app.
    shot.pointer(x + 2.0, y, false);
    assert_eq!(
        hovered(&shot.render()),
        (true, true),
        "moved over the section"
    );
    shot.pointer(x + 2.0, y, true);
    assert_eq!(ui.get_current(), 1, "a click with the tooltip open");
    shot.pointer(x + 2.0, y, true);
    assert_eq!(ui.get_current(), -1);
    // Another app's segment takes the ring over; then off the bar, nothing is hovered.
    let claude = theme.get_series().row_data(0).unwrap();
    let (other, _) = find(&first, shot.width, claude);
    shot.pointer(other, y, false);
    let pixels = shot.render();
    assert!(ring(&pixels, other) && !ring(&pixels, x), "moved");
    shot.pointer(4.0, 4.0, false);
    assert_eq!(hovered(&shot.render()), (false, false), "left");

    // #88: a click on an app's section selects its row and offers End; a second click, or
    // Escape, deselects it.
    shot.pointer(x, y, true);
    assert_eq!(
        (ui.get_current(), ui.get_end_name().as_str()),
        (1, "Android emulator · guide35")
    );
    shot.pointer(x, y, true);
    assert_eq!(ui.get_current(), -1);
    shot.pointer(x, y, true);
    assert_eq!(ui.get_current(), 1);
    shot.tap(Key::Escape);
    assert_eq!(ui.get_current(), -1);

    // In the shortest window the page scrolls to the row too: its swatch, left of the name,
    // comes into sight.
    shot.window.set_size(PhysicalSize::new(shot.width, 480));
    let short = Shot {
        height: 480,
        now: shot.now.clone(),
        window: shot.window.clone(),
        ..shot
    };
    let swatch = |pixels: &[Rgb8Pixel]| {
        (0..pixels.len()).any(|i| (i as u32 % short.width) < 60 && same(pixels[i], android))
    };
    let (x, y) = find(&short.render(), short.width, android);
    assert!(!swatch(&short.render()), "the row starts out of sight");
    short.pointer(x, y, true);
    assert_eq!(ui.get_current(), 1);
    assert!(swatch(&short.render()), "the row scrolled into sight");

    // #71: a jump past an expanded app of 200 processes, rows with a details line, lands on the
    // row: clicking T3 Code's section shows its swatch. T3 Code is expanded too, so its row is
    // far from the table's end, where a list view's guess would be put right.
    shot.window
        .set_size(PhysicalSize::new(shot.width, shot.height));
    let mut long = crate::sample::snapshot();
    let processes = || {
        (0..200)
            .map(|pid| crate::model::Part {
                group: None,
                name: "node".into(),
                detail: pid.to_string(),
                start: 0,
                about: crate::model::ProcessAbout {
                    owner: None,
                    started: Some("09:12".into()),
                    args: Some(format!("node worker.js --id {pid}")),
                },
                ram: Some(1 << 20),
                swap: Some(0),
                cpu: 0.0,
                disk_per_s: None,
                net_per_s: Some((0, 0)),
            })
            .collect()
    };
    long.apps[1].parts = processes();
    long.apps[3].parts = processes();
    crate::present(&ui, long);
    toggle(&ui, "Android emulator");
    toggle(&ui, "T3 Code");
    let t3 = theme.get_series().row_data(3).unwrap();
    let in_sight = |pixels: &[Rgb8Pixel]| {
        (0..pixels.len()).any(|i| (i as u32 % shot.width) < 60 && same(pixels[i], t3))
    };
    let pixels = shot.render();
    assert!(!in_sight(&pixels), "T3 Code's row starts out of sight");
    let (x, y) = find(&pixels, shot.width, t3);
    shot.pointer(x, y, true);
    assert_eq!(ui.get_end_name().as_str(), "T3 Code");
    assert!(
        in_sight(&shot.render()),
        "T3 Code's row scrolled into sight"
    );
    // A refresh that keeps the rows' number but moves the 200 detailed rows from below the view
    // to above it, the table scrolled 100 rows down: rows are still drawn in the view (the
    // name column holds text), not where the old order put them.
    shot.tap(Key::Escape);
    toggle(&ui, "T3 Code");
    toggle(&ui, "Claude agents");
    let mut plain = crate::sample::snapshot();
    plain.apps[0].parts = processes();
    plain.apps[0]
        .parts
        .iter_mut()
        .for_each(|p| p.about = crate::model::ProcessAbout::default());
    plain.apps[1].parts = processes();
    crate::present(&ui, plain);
    let rows = ui.get_rows().row_count();
    let scroll = |delta_y: f32| {
        shot.window.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(300.0, 700.0),
            delta_x: 0.0,
            delta_y,
        });
        shot.window.dispatch_event(WindowEvent::PointerExited);
    };
    scroll(100_000.0);
    scroll(-100.0 * 28.0);
    let text = |pixels: &[Rgb8Pixel]| {
        (500..820)
            .flat_map(|y| (90..330).map(move |x| pixels[y * shot.width as usize + x]))
            .filter(|p| p.r > 200 && p.g > 200 && p.b > 200)
            .count()
    };
    assert!(text(&shot.render()) > 200, "rows in view before");
    let mut moved = crate::sample::snapshot();
    moved.apps[0].parts = processes();
    moved.apps[0]
        .parts
        .iter_mut()
        .for_each(|p| p.about = crate::model::ProcessAbout::default());
    moved.apps[1].parts = processes();
    moved.apps[1].ram = 40 << 30;
    crate::present(&ui, moved);
    assert_eq!(ui.get_rows().row_count(), rows);
    assert!(text(&shot.render()) > 200, "rows in view after the reorder");
}

/// #99: one pointer click on a button acts, though it hasn't the focus: the menu button opens
/// the theme menu, the ⓘ button the swap popup, Kill its question, and the question's Kill
/// kills. Each click lands on the middle of the laid-out button, wherever the fonts put it.
/// Nothing is signalled: the plan looks in an empty /proc of the test's own, and the strip says
/// why.
#[test]
fn one_click_acts() {
    let (shot, ui) = sample_window();
    let click = |label: &str| {
        let button = ElementHandle::find_by_accessible_label(&ui, label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .unwrap_or_else(|| panic!("a button labelled {label}"));
        let (at, size) = (button.absolute_position(), button.size());
        shot.pointer(at.x + size.width / 2.0, at.y + size.height / 2.0, true);
    };
    let theme = ui.global::<Theme>();
    // Below the title bar, which in Breeze Dark has the popup's colour and the menu button's
    // focus ring after Escape.
    let popup = |pixels: &[Rgb8Pixel]| {
        pixels[32 * shot.width as usize..]
            .iter()
            .filter(|&&p| same(p, theme.get_popup()))
            .count()
    };
    let closed = popup(&shot.render());
    for label in ["Menu", "Memory pressure and swap"] {
        click(label);
        assert!(
            popup(&shot.render()) > closed + 5000,
            "one click on {label} opens it"
        );
        shot.tap(Key::Escape);
        assert_eq!(popup(&shot.render()), closed, "Escape closes {label}");
    }

    toggle(&ui, "Android emulator");
    ui.invoke_pick(2);
    assert_eq!(ui.get_end_full(), "qemu-system-x86_64 (4130176)");
    let proc = tempfile::tempdir().unwrap();
    crate::ENDING.with_borrow_mut(|e| e.system.proc_root = proc.path().into());
    click(&format!("Kill {}", ui.get_end_name()));
    let question = format!("Kill {}?", ui.get_end_full());
    assert!(
        ElementHandle::find_by_accessible_label(&ui, &question)
            .next()
            .is_some(),
        "one click on Kill opens the question"
    );
    click("Kill");
    assert_eq!(
        ui.get_strip(),
        "Could not kill qemu-system-x86_64: Nothing to end: it has exited.",
        "one click on the question's Kill acts"
    );
}

/// #120: Change shortcut… records the next keys with Ctrl, Alt or Win; Escape alone stops
/// recording, while Win+Esc is recorded.
#[test]
fn shortcut_records_keys() {
    let (shot, ui) = sample_window();
    let shortcut = ui.global::<Shortcut>();
    shortcut.set_shown(true);
    shortcut.set_keys("Win+Esc".into());
    let pressed = Rc::new(std::cell::RefCell::new(Vec::new()));
    shortcut.on_pressed({
        let pressed = pressed.clone();
        move |text, ctrl, alt, shift, win| {
            pressed
                .borrow_mut()
                .push((text.to_string(), ctrl, alt, shift, win));
        }
    });
    // Home to the first theme, then Down past the other three themes and three language items to
    // Change shortcut….
    let button = ElementHandle::find_by_accessible_label(&ui, "Menu")
        .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
        .expect("the menu button");
    let (at, size) = (button.absolute_position(), button.size());
    shot.pointer(at.x + size.width / 2.0, at.y + size.height / 2.0, true);
    shot.tap(Key::Home);
    for _ in 0..7 {
        shot.tap(Key::DownArrow);
    }
    shot.tap(Key::Return);
    assert!(shortcut.get_recording());
    shot.key(Key::Control, true);
    shot.key(Key::Alt, true);
    assert_eq!(shortcut.get_held(), "Ctrl+Alt+…");
    shot.tap("k");
    shot.key(Key::Alt, false);
    shot.key(Key::Control, false);
    assert_eq!(*pressed.borrow(), [("k".into(), true, true, false, false)]);

    // The app stops recording once it takes keys; here, Escape alone stops it.
    shot.tap(Key::Escape);
    assert!(!shortcut.get_recording(), "Escape alone stops recording");
    assert_eq!(pressed.borrow().len(), 1);
    shot.tap(Key::Return);
    shot.key(Key::Meta, true);
    shot.tap(Key::Escape);
    shot.key(Key::Meta, false);
    assert_eq!(
        pressed.borrow()[1..],
        [("\u{1b}".into(), false, false, false, true)],
        "Win+Esc is recorded"
    );
    // Releasing all modifiers clears `held`.
    assert_eq!(shortcut.get_held(), "");
    shot.tap(Key::Escape);
    assert!(!shortcut.get_recording());

    // Activating "Change shortcut…" directly also focuses and records.
    shot.render();
    let change = ElementHandle::find_by_accessible_label(&ui, "Change shortcut…")
        .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
        .expect("Change shortcut… button");
    change.invoke_accessible_default_action();
    assert!(shortcut.get_recording());
    shot.key(Key::Control, true);
    shot.key(Key::Alt, true);
    shot.tap("m");
    shot.key(Key::Alt, false);
    shot.key(Key::Control, false);
    assert_eq!(
        pressed.borrow()[2..],
        [("m".into(), true, true, false, false)],
        "pointer-started recording captures chords"
    );
    shot.tap(Key::Escape);

    // When unavailable (non-KDE Linux), the controls are hidden while the muted note stays shown.
    shortcut.set_unavailable("Global shortcuts require KDE Plasma.".into());
    shot.render();
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "Change shortcut…")
            .next()
            .is_none(),
        "Change shortcut… is hidden when unavailable"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "Global shortcuts require KDE Plasma.")
            .next()
            .is_some(),
        "unavailable note is shown"
    );
}

/// #147: parts that claim more than their bar's total, read moments apart, still fit inside its
/// card: each section, down to the last, in every theme.
#[test]
fn bars_stay_inside_their_cards() {
    let (shot, ui) = sample_window();
    let mut s = crate::sample::snapshot();
    s.free = s.ram_total;
    let (swap, _) = s.swap.unwrap();
    s.apps[0].swap = 2 * swap;
    let (_, vram) = s.vram.unwrap();
    s.apps[0].vram = Some(2 * vram);
    crate::present(&ui, s);
    // The RAM page's bars, then the GPU page's.
    for (choice, page) in [ThemeChoice::Light, ThemeChoice::Dark, ThemeChoice::Sebchat]
        .into_iter()
        .flat_map(|c| [(c, 0), (c, 1)])
    {
        ui.global::<Theme>().set_choice(choice);
        ui.set_page(page);
        shot.render();
        let bars = i_slint_backend_testing::ElementQuery::from_root(&ui)
            .match_accessible_role(AccessibleRole::List)
            .find_all();
        let mut checked = 0;
        for bar in bars {
            let label = bar.accessible_label().unwrap_or_default();
            let swap = format!("{},", crate::model::LABELS.swap);
            if !(label.starts_with("Memory,")
                || label.starts_with(&swap)
                || label.contains(" VRAM,")
                || label.contains(" Available Memory,"))
            {
                continue;
            }
            let right = bar.absolute_position().x + bar.size().width;
            for section in bar
                .query_descendants()
                .match_accessible_role(AccessibleRole::ListItem)
                .find_all()
            {
                let end = section.absolute_position().x + section.size().width;
                assert!(
                    end <= right + 0.5,
                    "{choice:?}, {label}: {:?} ends {} px past the bar",
                    section.accessible_label(),
                    end - right
                );
            }
            checked += 1;
        }
        assert!(
            checked >= 2,
            "{choice:?}, page {page}: {checked} bars checked"
        );
    }
}

/// #132: in a window of the same size, SebChat's tiles, bars and table sit where Breeze Light's
/// do: its 3 px outline and its own title bar take their room from the margins, not from the
/// contents. Windows Light's too (#114), with its smaller Segoe UI. Across, exactly; down, within 1 px, and only with the desktop's Noto Sans, which
/// SebChat was matched to: Breeze's heights follow the system's font.
#[test]
fn sebchat_lines_up_with_breeze() {
    let (shot, ui) = sample_window();
    ui.global::<Theme>().set_choice(ThemeChoice::Light);
    let find = |ui: &MainWindow, label: &str| {
        let e = ElementHandle::find_by_accessible_label(ui, label)
            .find(|e| {
                matches!(
                    e.accessible_role(),
                    Some(AccessibleRole::ListItem | AccessibleRole::List)
                )
            })
            .unwrap_or_else(|| panic!("{label}"));
        (e.absolute_position(), e.size())
    };
    // The CPU tile and the header across; the tile's height, the header's distance below the
    // tile's top (the bars card's height decides both), the Memory and Swap bars' and the rows'
    // height down.
    let measure = |ui: &MainWindow| {
        let ((tile, tile_size), (header, header_size)) = (find(ui, "CPU"), find(ui, "Columns"));
        let rows = ElementHandle::find_by_element_id(ui, "Table::view")
            .next()
            .unwrap()
            .size();
        // The bars by their accessible labels ("Memory, 14.5 GB used of 15.3 GB").
        let bar = |title: &str| {
            i_slint_backend_testing::ElementQuery::from_root(ui)
                .match_accessible_role(AccessibleRole::List)
                .find_all()
                .into_iter()
                .find(|e| {
                    e.accessible_label()
                        .is_some_and(|l| l.starts_with(&format!("{title}, ")))
                })
                .unwrap_or_else(|| panic!("the {title} bar"))
                .absolute_position()
                .y
                - tile.y
        };
        (
            [tile.x, tile_size.width, header.x, header_size.width],
            [
                tile_size.height,
                bar("Memory"),
                bar("Swap"),
                header.y - tile.y,
                rows.height,
            ],
        )
    };
    // #134: the ☰ menu's fill, its left and right edges within the 2 px SebChat's thicker
    // frame takes, also maximised; the swap popup's left edge and its width. Then, in short
    // windows (as `scripts/screenshots` draws them, the page scrolling) with each page shown,
    // how far the search field's bottom lies above the window's bottom edge: compared below
    // with the heights, as it depends on the font.
    type Checks = Vec<(String, f32, f32)>;
    let popups = |shot: &Shot, drop: u32| -> (Checks, Vec<(String, f32)>) {
        // Where the pixels that a popup's opening changes lie across, or only those it turns this
        // colour: the menu's fill. Elements in a popup report positions within the popup, not
        // the window.
        let bounds = |at: &Shot, button: &str, colour: Option<slint::Color>| {
            let closed = at.render();
            let e = ElementHandle::find_by_accessible_label(&ui, button)
                .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
                .unwrap();
            let (p, size) = (e.absolute_position(), e.size());
            at.pointer(p.x + size.width / 2.0, p.y + size.height / 2.0, true);
            let open = at.render();
            // A popup's own width, which sizes within it are true to.
            let width = ElementHandle::find_by_accessible_label(&ui, button)
                .find(|e| e.accessible_role() == Some(AccessibleRole::Groupbox))
                .map_or(0.0, |e| e.size().width);
            at.tap(Key::Escape);
            let xs: Vec<u32> = (0..open.len())
                .filter(|&i| match colour {
                    Some(c) => same(open[i], c) && !same(closed[i], c),
                    None => open[i] != closed[i],
                })
                .map(|i| i as u32 % at.width)
                .collect();
            let (left, right) = (*xs.iter().min().unwrap(), *xs.iter().max().unwrap());
            [left as f32, right as f32, width]
        };
        let theme = ui.global::<Theme>();
        let frame = ui.global::<WindowFrame>();
        let [menu_left, menu_right, _] = bounds(shot, "Menu", Some(theme.get_popup()));
        let [swap_left, _, swap_width] = bounds(shot, "Memory pressure and swap", None);
        // Maximised: no shadow, so the window is the size it is seen at.
        frame.set_maximized(true);
        let full = Shot {
            width: shot.width - drop,
            height: shot.height - drop,
            now: shot.now.clone(),
            window: shot.window.clone(),
        };
        full.window
            .set_size(PhysicalSize::new(full.width, full.height));
        let [max_left, max_right, _] = bounds(&full, "Menu", Some(theme.get_popup()));
        frame.set_maximized(false);
        let across: Checks = vec![
            ("menu's left".into(), menu_left, 3.0),
            ("menu's right".into(), menu_right, 3.0),
            ("maximised menu's left".into(), max_left, 3.0),
            ("maximised menu's right".into(), max_right, 3.0),
            ("swap popup's left".into(), swap_left, 0.0),
            ("swap popup's width".into(), swap_width, 0.0),
        ];
        let mut down = vec![];
        for width in [1000, 760, 1600] {
            let height = 480;
            let short = Shot {
                width: width + drop,
                height: height + drop,
                now: shot.now.clone(),
                window: shot.window.clone(),
            };
            short
                .window
                .set_size(PhysicalSize::new(short.width, short.height));
            for (page, name) in ["RAM", "VRAM", "Disk"].iter().enumerate() {
                ui.set_page(page as i32);
                short.render();
                // Not found when scrolled out of view: NaN, which no comparison passes.
                let field =
                    ElementHandle::find_by_accessible_label(&ui, "Search apps, groups or PIDs")
                        .next();
                down.push((
                    format!("search field above a {width}×{height} window's bottom, {name} page"),
                    field.map_or(f32::NAN, |f| {
                        height as f32 - f.absolute_position().y - f.size().height
                    }),
                ));
                if page == 1 {
                    down.extend(
                        gpu_page(&ui)
                            .into_iter()
                            .map(|(what, at)| (format!("GPU page, {width}×{height}: {what}"), at)),
                    );
                }
            }
            ui.set_page(0);
        }
        // The GPU page the tallest, just past the pages' floor: its bars the RAM page's, the
        // first with a legend row more. Measured on the RAM page, as switching pages moves
        // nothing.
        let short = Shot {
            width: 1600 + drop,
            height: 480 + drop,
            now: shot.now.clone(),
            window: shot.window.clone(),
        };
        short
            .window
            .set_size(PhysicalSize::new(short.width, short.height));
        let (memory, swap) = (ui.get_memory(), ui.get_swap());
        let (vram, igpu, has_igpu) = (ui.get_vram(), ui.get_igpu_memory(), ui.get_has_igpu());
        ui.set_memory(vram.clone());
        ui.set_swap(igpu.clone());
        let mut long = memory.clone();
        long.segments = Rc::new(slint::VecModel::from(
            (0..5)
                .flat_map(|_| memory.segments.iter())
                .collect::<Vec<_>>(),
        ))
        .into();
        ui.set_vram(long);
        ui.set_igpu_memory(swap.clone());
        ui.set_has_igpu(true);
        // Where it is tallest, SebChat's GPU page gives up its gap and bar height instead, so
        // only nothing past its end is checked.
        ui.set_page(1);
        short.render();
        gpu_page(&ui);
        ui.set_page(0);
        short.render();
        let field =
            ElementHandle::find_by_accessible_label(&ui, "Search apps, groups or PIDs").next();
        down.push((
            "search field above a 1600×480 window's bottom, the GPU page the tallest".into(),
            field.map_or(f32::NAN, |f| {
                480.0 - f.absolute_position().y - f.size().height
            }),
        ));
        ui.set_memory(memory);
        ui.set_swap(swap);
        ui.set_vram(vram);
        ui.set_igpu_memory(igpu);
        ui.set_has_igpu(has_igpu);
        shot.window
            .set_size(PhysicalSize::new(shot.width, shot.height));
        shot.render();
        (across, down)
    };
    shot.render();
    let (light_across, light_down) = measure(&ui);
    let (light_popups, light_short) = popups(&shot, 0);
    ui.global::<Theme>().set_windows(true);
    shot.render();
    let (windows_across, windows_down) = measure(&ui);
    assert_eq!(windows_across, light_across, "Windows Light across");
    let (windows_popups, windows_short) = popups(&shot, 0);
    ui.global::<Theme>().set_windows(false);
    ui.global::<Theme>().set_choice(ThemeChoice::Sebchat);
    let drop = ui.global::<WindowFrame>().get_drop() as u32;
    let sebchat = Shot {
        width: shot.width + drop,
        height: shot.height + drop,
        now: shot.now.clone(),
        window: shot.window.clone(),
    };
    sebchat
        .window
        .set_size(PhysicalSize::new(sebchat.width, sebchat.height));
    sebchat.render();
    let (across, down) = measure(&ui);
    assert_eq!(across, light_across, "across");
    let (sebchat_popups, sebchat_short) = popups(&sebchat, drop);

    // #134: a tooltip by the window's right edge stays inside the window as seen, clear of
    // SebChat's shadow: hovering the Memory bar's last section, Free, opens it and leaves the
    // shadow's pixels as they were.
    let shadow = |pixels: &[Rgb8Pixel]| -> Vec<Rgb8Pixel> {
        (pixels.chunks(sebchat.width as usize))
            .flat_map(|row| row[shot.width as usize..].to_vec())
            .collect()
    };
    sebchat.pointer(4.0, 4.0, false);
    let closed = sebchat.render();
    let memory = i_slint_backend_testing::ElementQuery::from_root(&ui)
        .match_accessible_role(AccessibleRole::List)
        .find_all()
        .into_iter()
        .find(|e| {
            e.accessible_label()
                .is_some_and(|l| l.starts_with("Memory, "))
        })
        .unwrap();
    let (at, size) = (memory.absolute_position(), memory.size());
    sebchat.pointer(at.x + size.width - 4.0, at.y + size.height / 2.0, false);
    sebchat.wait(Duration::from_millis(800));
    let open = sebchat.render();
    // SebChat's tooltip has the card's colour: what changes is its frame and words.
    let changed = (open.iter().zip(&closed)).filter(|(a, b)| a != b).count();
    assert!(
        changed > 2000,
        "the tooltip opens ({changed} pixels change)"
    );
    assert!(
        shadow(&open) == shadow(&closed),
        "a tooltip at the right edge stays off the shadow"
    );
    sebchat.pointer(4.0, 4.0, false);
    for (theme, popups) in [
        ("SebChat", &sebchat_popups),
        ("Windows Light", &windows_popups),
    ] {
        for ((name, a, tolerance), (_, b, _)) in popups.iter().zip(&light_popups) {
            assert!(
                (a - b).abs() <= *tolerance,
                "{name}: {theme} {a}, Breeze Light {b}"
            );
        }
    }
    let sans = std::process::Command::new("fc-match")
        .args(["-f", "%{family}", "sans-serif"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    if sans.starts_with("Noto Sans") {
        let names = [
            "tile height",
            "Memory bar",
            "Swap bar",
            "header below the tile",
            "rows' height",
        ];
        let light_down: Vec<f32> = light_down
            .into_iter()
            .chain(light_short.into_iter().map(|(_, b)| b))
            .collect();
        // With equal margins on all four sides (`14 px` inside SebChat's 3 px outline, `16 px` in
        // Breeze and Windows), each theme's taller title bar / frame shifts the vertical room left
        // for `rows' height` and the 480 px short-window search field by a fixed amount, while the
        // top card's heights and GPU page geometry still match Breeze within 1 px.
        for (theme, down, short, rows_delta, short_delta) in [
            ("SebChat", down, sebchat_short, -19.0f32, -8.0f32),
            (
                "Windows Light",
                windows_down,
                windows_short,
                -2.0f32,
                -2.0f32,
            ),
        ] {
            let down = names.iter().map(|n| n.to_string()).zip(down).chain(short);
            for ((name, a), b) in down.zip(&light_down) {
                let expected = if name == "rows' height" {
                    *b + rows_delta
                } else if name.starts_with("search field above ") {
                    *b + short_delta
                } else {
                    *b
                };
                assert!(
                    (a - expected).abs() <= 1.0,
                    "{name}: {theme} {a}, expected {expected} (Breeze Light {b})"
                );
            }
        }
    } else {
        // CI installs Noto Sans, so the check that guards merges never skips.
        assert!(
            std::env::var_os("CI").is_none(),
            "CI needs Noto Sans; the sans font is {sans:?}"
        );
        eprintln!("down not compared: the sans font is {sans:?}, not Noto Sans");
    }

    // #96: the bars card's pages, in the default window, the shortest, the narrowest and a
    // wide short one. Each page's panel and what it holds across, the same in both themes, and
    // inside its panel: the Disk page's chart gives way to its column only when the width runs
    // out, so Rescan, the sizes and the shares stay in the card, and to the panel's height
    // where a short SebChat window takes it (#134).
    let (mut mount, mut scan) = crate::disk::tests::sample();
    (mount.used, scan.used) = (552 << 30, 552 << 30);
    crate::DISK.set(Default::default());
    crate::DISK.with_borrow_mut(|d| {
        d.set_drives(vec![mount.clone()]);
        d.add("/".into(), scan);
    });
    crate::setup_pages(&ui, 0, vec![mount], None, |_| {});
    let pages = |ui: &MainWindow, at: &Shot| {
        // The RAM and GPU pages' positions, then the Disk page's.
        let (mut across, mut disk, mut chart) = (Vec::new(), Vec::new(), 0.0);
        // The Disk page a second time zoomed into home, with the path beside the picker.
        for (page, name, zoomed) in [
            (0, "RAM", false),
            (1, "VRAM", false),
            (2, "Disk", false),
            (2, "Disk", true),
        ] {
            ui.set_page(page);
            if zoomed {
                ui.invoke_disk_row(0);
            }
            crate::show_disk(ui);
            at.render();
            let panel = ElementHandle::find_by_accessible_label(ui, name)
                .find(|e| e.accessible_role() == Some(AccessibleRole::TabPanel))
                .unwrap_or_else(|| panic!("the {name} page"));
            let (start, size) = (panel.absolute_position(), panel.size());
            let across = if page == 2 { &mut disk } else { &mut across };
            across.extend([start.x, size.width]);
            for e in panel
                .query_descendants()
                .match_predicate(|e| {
                    matches!(
                        e.accessible_role(),
                        Some(
                            AccessibleRole::List
                                | AccessibleRole::ListItem
                                | AccessibleRole::Button
                        )
                    )
                })
                .find_all()
            {
                let (p, s) = (e.absolute_position(), e.size());
                let label = e.accessible_label().unwrap_or_default();
                assert!(
                    p.x + s.width <= start.x + size.width + 0.5,
                    "{label:?} runs past the {name} page at {} px wide",
                    at.width
                );
                if label == "Disk space by folder" && !zoomed {
                    chart = s.width;
                    // The chart is as tall as it is wide.
                    assert!(
                        s.width <= size.height + 0.5,
                        "the {}px chart is taller than its {}px panel at {}×{}",
                        s.width,
                        size.height,
                        at.width,
                        at.height
                    );
                }
                // A button's width is its text's, in each theme's font.
                if e.accessible_role() != Some(AccessibleRole::Button) {
                    across.extend([p.x, s.width]);
                }
            }
        }
        ui.invoke_disk_crumb(0);
        ui.set_page(0);
        (across, disk, chart)
    };
    for (width, height) in [(1000, 844), (1000, 480), (760, 480), (1600, 480)] {
        ui.global::<Theme>().set_choice(ThemeChoice::Light);
        let light = Shot {
            width,
            height,
            now: shot.now.clone(),
            window: shot.window.clone(),
        };
        light.window.set_size(PhysicalSize::new(width, height));
        let breeze = pages(&ui, &light);
        // #114: Windows Light and Dark, in the narrowest window: the pages and what they hold,
        // and the search field below them, where Breeze Light has them.
        if width == 760 {
            let search = |ui: &MainWindow| {
                let f = ElementHandle::find_by_accessible_label(ui, "Search apps, groups or PIDs")
                    .find(|e| e.accessible_role() == Some(AccessibleRole::TextInput))
                    .unwrap();
                (f.absolute_position(), f.size())
            };
            let field = search(&ui);
            for choice in [ThemeChoice::Light, ThemeChoice::Dark] {
                ui.global::<Theme>().set_choice(choice);
                ui.global::<Theme>().set_windows(true);
                assert!(
                    pages(&ui, &light) == breeze,
                    "the pages in Windows {choice:?} at {width}×{height}"
                );
                light.render();
                let expected_field = (LogicalPosition::new(field.0.x, field.0.y + 2.0), field.1);
                assert_eq!(
                    search(&ui),
                    expected_field,
                    "the search field in Windows {choice:?} at {width}×{height}"
                );
            }
            ui.global::<Theme>().set_windows(false);
        }
        ui.global::<Theme>().set_choice(ThemeChoice::Sebchat);
        let sebchat = Shot {
            width: width + drop,
            height: height + drop,
            now: shot.now.clone(),
            window: shot.window.clone(),
        };
        sebchat
            .window
            .set_size(PhysicalSize::new(sebchat.width, sebchat.height));
        let (across, disk, chart) = pages(&ui, &sebchat);
        assert_eq!(across, breeze.0, "the pages across at {width}×{height}");
        // A short SebChat window whose page the floor sets takes its title bar's room from the
        // chart, which moves what lies beside it.
        if chart == breeze.2 {
            assert_eq!(disk, breeze.1, "the Disk page across at {width}×{height}");
        } else {
            assert!(
                height == 480 && chart < breeze.2,
                "the sunburst at {width}×{height}: SebChat {chart} px, Breeze Light {} px",
                breeze.2
            );
        }
        // Breeze's size wherever the width allows it.
        eprintln!("the sunburst at {width}×{height}: {chart} px");
        if width == 1000 {
            assert_eq!(chart, 270.0, "the sunburst at {width}×{height}");
        }
    }
}

/// #121: the Maximise button tells Windows where it lies, for Snap layouts: where it is drawn in
/// each theme, short of the 6 px top resize edge unless maximised, and again after a theme change.
#[test]
fn maximise_button_place() {
    let (shot, ui) = sample_window();
    let frame = ui.global::<WindowFrame>();
    let place = || {
        [
            frame.get_maximize_x(),
            frame.get_maximize_y(),
            frame.get_maximize_width(),
            frame.get_maximize_height(),
        ]
    };
    for (choice, windows) in [
        (ThemeChoice::Light, false),
        (ThemeChoice::Light, true),
        (ThemeChoice::Sebchat, true),
    ] {
        for maximized in [false, true] {
            ui.global::<Theme>().set_choice(choice);
            ui.global::<Theme>().set_windows(windows);
            frame.set_maximized(maximized);
            shot.render();
            let label = if maximized { "Restore" } else { "Maximise" };
            let button = ElementHandle::find_by_accessible_label(&ui, label)
                .next()
                .unwrap();
            let (p, s) = (button.absolute_position(), button.size());
            let top = if maximized { p.y } else { p.y.max(6.0) };
            assert_eq!(
                place(),
                [p.x, top, s.width, p.y + s.height - top],
                "{choice:?}, Windows {windows}, maximised {maximized}"
            );
        }
    }
    frame.set_maximized(false);
}

/// #114: Windows Light and Dark draw Segoe UI but lay everything out where Breeze Light does:
/// every element a screen reader sees, in each page (the Disk page also zoomed in, with its path),
/// at the default size and the smallest. The one exception is a run of texts on a line: there a
/// text another follows is as wide as its drawn words, and what follows starts right after them,
/// as far after as in Breeze.
#[test]
fn windows_lines_up_with_breeze() {
    let (shot, ui) = sample_window();
    let theme = ui.global::<Theme>();
    let (mut mount, mut scan) = crate::disk::tests::sample();
    (mount.used, scan.used) = (552 << 30, 552 << 30);
    crate::DISK.set(Default::default());
    crate::DISK.with_borrow_mut(|d| {
        d.set_drives(vec![mount.clone()]);
        d.add("/".into(), scan);
    });
    crate::setup_pages(&ui, 0, vec![mount], None, |_| {});
    type Geometry = Vec<(String, [f32; 4])>;
    let geometry = |ui: &MainWindow, y_shift: f32, list_h_shift: f32| -> Geometry {
        i_slint_backend_testing::ElementQuery::from_root(ui)
            .match_predicate(|e| {
                e.accessible_role()
                    .is_some_and(|r| r != AccessibleRole::None)
            })
            .find_all()
            .iter()
            // Below the title bar, which is Windows 11's own (#121).
            .filter(|e| e.absolute_position().y >= 33.0)
            .map(|e| {
                let (p, s) = (e.absolute_position(), e.size());
                let key = format!("{:?} {:?}", e.accessible_role(), e.accessible_label());
                let h = if key == "Some(List) Some(\"Apps\")" {
                    s.height + list_h_shift
                } else {
                    s.height
                };
                (key, [p.x, p.y - y_shift, s.width, h])
            })
            .collect()
    };
    let (mut leaders, mut followers) = (Vec::new(), Vec::new());
    for (width, height) in [(1000, 844), (760, 480)] {
        let at = Shot {
            width,
            height,
            now: shot.now.clone(),
            window: shot.window.clone(),
        };
        at.window.set_size(PhysicalSize::new(width, height));
        for (page, zoomed) in [(0, false), (1, false), (2, false), (2, true)] {
            let view = format!(
                "page {page}{}, {width}×{height}",
                if zoomed { " zoomed" } else { "" }
            );
            let mut seen = Vec::new();
            for (choice, windows) in [
                (ThemeChoice::Light, false),
                (ThemeChoice::Light, true),
                (ThemeChoice::Dark, true),
            ] {
                theme.set_choice(choice);
                theme.set_windows(windows);
                ui.set_page(page);
                if zoomed {
                    ui.invoke_disk_row(0);
                }
                crate::show_disk(&ui);
                let pixels = at.render();
                // Windows' title bar is 2 px taller than Breeze's and both use equal 16 px padding,
                // shifting content down 2 px and taking 2 px from the Apps list when the page fits.
                let y_shift = if windows { 2.0 } else { 0.0 };
                let list_h_shift = if windows && height == 844 { 2.0 } else { 0.0 };
                seen.push((geometry(&ui, y_shift, list_h_shift), pixels));
                if zoomed {
                    ui.invoke_disk_crumb(0);
                }
            }
            let breeze = &seen[0].0;
            for (name, (windows, pixels)) in
                [("Windows Light", &seen[1]), ("Windows Dark", &seen[2])]
            {
                let keys = |g: &Geometry| g.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
                assert_eq!(
                    keys(breeze),
                    keys(windows),
                    "{name}, {view}: the same elements"
                );
                let same_line =
                    |a: &[f32; 4], b: &[f32; 4]| a[1] < b[1] + b[3] && b[1] < a[1] + a[3];
                // Leaders: narrower than in Breeze, where they were. Their drawn words end at
                // their right edge: ink in their last 3 px, none in the 2 px past it.
                // Leaders: narrower than in Breeze, on the same line. Their drawn words end at
                // their right edge: ink in their last 3 px, none in the 2 px past it.
                let narrower =
                    |b: &[f32; 4], w: &[f32; 4]| w[1] == b[1] && w[3] == b[3] && w[2] < b[2];
                // Followers: moved left on their line, as far after a leader before them as in
                // Breeze; a follower can lead the next text (a path's parts).
                let follows = |b: &[f32; 4], w: &[f32; 4]| {
                    w[1] == b[1]
                        && w[3] == b[3]
                        && w[0] < b[0]
                        && breeze.iter().zip(windows).any(|((_, lb), (_, lw))| {
                            narrower(lb, lw)
                                && same_line(lw, w)
                                && lw[0] + lw[2] <= w[0]
                                && w[0] - (lw[0] + lw[2]) == b[0] - (lb[0] + lb[2])
                        })
                };
                let mut moved = Vec::new();
                for ((key, b), (_, w)) in breeze.iter().zip(windows) {
                    if b == w {
                        continue;
                    }
                    let follower = follows(b, w);
                    let leader = narrower(b, w) && (w[0] == b[0] || follower);
                    if leader {
                        leaders.push(key.clone());
                        if follower {
                            followers.push(key.clone());
                        }
                        // `w[1]` is normalised by `y_shift` for comparison against Breeze; recover
                        // the actual pixel row in `pixels` when checking ink at the right edge.
                        let y_actual = w[1] + 2.0;
                        let (right, y0, y1) = (
                            (w[0] + w[2]).round() as usize,
                            y_actual.ceil() as usize,
                            (y_actual + w[3]).floor() as usize,
                        );
                        let px = |x: usize, y: usize| pixels[y * width as usize + x];
                        let ink = (y0..y1)
                            .any(|y| (right - 3..right).any(|x| px(x, y) != px(right + 1, y)));
                        let clear = (y0..y1).all(|y| px(right, y) == px(right + 1, y));
                        assert!(
                            ink && clear,
                            "{name}, {view}: {key}'s words end at its edge {right}"
                        );
                    } else if follower && (w[2] == b[2] || w[0] + w[2] == b[0] + b[2]) {
                        // The same size, or an elided one up to the same right edge.
                        followers.push(key.clone());
                    } else {
                        moved.push(format!("{key}: {b:?} -> {w:?}"));
                    }
                }
                assert!(
                    moved.is_empty(),
                    "{name}, {view}: moved from Breeze Light:\n{}",
                    moved.join("\n")
                );
            }
        }
    }
    // The rows' names before their details, the Swap title before its ⓘ, the path's parts.
    for (key, runs) in [
        ("Some(Text) Some(\"Claude agents\")", &leaders),
        ("Some(Text) Some(\"17 agents\")", &followers),
        ("Some(Text) Some(\"Swap\")", &leaders),
        (
            "Some(Button) Some(\"Memory pressure and swap\")",
            &followers,
        ),
        ("Some(Text) Some(\"›\")", &leaders),
        ("Some(Button) Some(\"home\")", &followers),
    ] {
        assert!(runs.contains(&key.to_string()), "{key} in a run");
    }
    theme.set_windows(false);
}

/// `scripts/bench processes`: the CPU one refresh costs, reading and showing it, with the app
/// that holds the group `SEBWATCH_BENCH_GROUP` (relative to the cgroup root) folded, then
/// expanded. Prints one line each.
#[test]
#[ignore = "needs a large group; run through scripts/bench processes"]
fn bench_refresh() {
    const READS: u32 = 10;
    let group = std::env::var("SEBWATCH_BENCH_GROUP").expect("SEBWATCH_BENCH_GROUP names a group");
    let leaf = group.rsplit('/').next().unwrap();
    // This thread's CPU time in seconds: schedstat's first field is in ns.
    let cpu = || {
        let stat = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
        stat.split_whitespace()
            .next()
            .unwrap()
            .parse::<f64>()
            .unwrap()
            / 1e9
    };
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let now = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Offscreen {
        window: window.clone(),
        now: now.clone(),
    }))
    .unwrap();
    let shot = Shot {
        window: window.clone(),
        now,
        width: 1000,
        height: 844,
    };

    let mut reader = crate::live::Reader::new();
    let first = reader.read(crate::REFRESH, &Default::default()).unwrap();
    let app = first
        .apps
        .iter()
        .find(|a| a.groups.iter().any(|g| g == leaf))
        .expect("the bench group belongs to an app");
    let (key, processes) = (app.key.clone(), app.pids.len());
    let ui = MainWindow::new().unwrap();
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    crate::setup(
        &ui,
        first,
        Default::default(),
        crate::ending::System::new(),
        |_| {},
        |_| {},
        |_| {},
    );
    ui.show().unwrap();
    window.set_size(PhysicalSize::new(shot.width, shot.height));
    shot.render();

    for label in ["folded", "expanded"] {
        if label == "expanded" {
            crate::VIEW.with_borrow_mut(|view| view.toggle(&key));
        }
        let expanded = crate::VIEW.with_borrow(|view| view.expanded().clone());
        // The first reading of an expanded app has no CPU yet, and the first frame lays it out.
        crate::present(&ui, reader.read(crate::REFRESH, &expanded).unwrap());
        shot.render();
        let (mut read, mut show) = (0.0, 0.0);
        for _ in 0..READS {
            let start = cpu();
            let snapshot = reader.read(crate::REFRESH, &expanded).unwrap();
            let read_end = cpu();
            crate::present(&ui, snapshot);
            shot.render();
            read += read_end - start;
            show += cpu() - read_end;
        }
        let ms = |s: f64| s * 1e3 / f64::from(READS);
        let core = 100.0 * (read + show) / f64::from(READS) / crate::REFRESH.as_secs_f64();
        println!(
            "BENCH {processes} processes, {label}: read {:.1} ms + show {:.1} ms per refresh, \
             {core:.2} % of one core at {} s",
            ms(read),
            ms(show),
            crate::REFRESH.as_secs()
        );
    }
}

/// #169: growing and shrinking the tile count at runtime in both narrow (1-col) and wide (2-col)
/// layouts must not panic in Slint's layout engine, and keeps every tile's position and size right.
#[test]
fn tiles_grow_and_shrink_without_panicking() {
    let (shot, ui) = sample_window();
    let sample_tiles: Vec<crate::Tile> = ui.get_tiles().iter().collect();
    assert!(
        sample_tiles.len() >= 4,
        "sample should have at least 4 tiles, got {}",
        sample_tiles.len()
    );
    let make_tiles = |n: usize| -> slint::ModelRc<crate::Tile> {
        let items: Vec<_> = (0..n)
            .map(|i| sample_tiles[i % sample_tiles.len()].clone())
            .collect();
        slint::ModelRc::from(Rc::new(slint::VecModel::from(items)))
    };

    for (width, wide) in [(1000, false), (1500, true)] {
        let height = 844;
        let at = Shot {
            width,
            height,
            now: shot.now.clone(),
            window: shot.window.clone(),
        };
        at.window.set_size(PhysicalSize::new(width, height));
        // Start with 1 tile, then grow and shrink in place via VecModel (as `refill` does).
        ui.set_tiles(make_tiles(1));
        at.render();
        let cols = if wide { 2 } else { 1 };
        for count in [1, 2, 3, 4, 2, 4, 3, 1, 4] {
            let model = ui.get_tiles();
            let vec = model
                .as_any()
                .downcast_ref::<slint::VecModel<crate::Tile>>()
                .expect("VecModel");
            while vec.row_count() > count {
                vec.remove(vec.row_count() - 1);
            }
            while vec.row_count() < count {
                let idx = vec.row_count();
                vec.push(sample_tiles[idx % sample_tiles.len()].clone());
            }
            at.render();

            let list = ElementHandle::find_by_accessible_label(&ui, "Totals")
                .find(|e| e.accessible_role() == Some(AccessibleRole::List))
                .expect("Totals tile list");
            let items: Vec<_> = list
                .query_descendants()
                .match_accessible_role(AccessibleRole::ListItem)
                .find_all();
            assert_eq!(
                items.len(),
                count,
                "wide={wide}: expected {count} tiles, got {}",
                items.len()
            );
            let origin = items[0].absolute_position();
            let row_h = items[0].size().height;
            for (i, item) in items.iter().enumerate() {
                let pos = item.absolute_position();
                let size = item.size();
                assert!(
                    (size.width - 180.0).abs() < 0.5,
                    "wide={wide}, count={count}, tile {i}: width {}",
                    size.width
                );
                assert!(
                    (size.height - row_h).abs() < 0.5,
                    "wide={wide}, count={count}, tile {i}: height {} != {row_h}",
                    size.height
                );
                let expected_x = origin.x + (i % cols) as f32 * (180.0 + 8.0);
                let expected_y = origin.y + (i / cols) as f32 * (row_h + 8.0);
                assert!(
                    (pos.x - expected_x).abs() < 0.5,
                    "wide={wide}, count={count}, tile {i}: x {} != {expected_x}",
                    pos.x
                );
                assert!(
                    (pos.y - expected_y).abs() < 0.5,
                    "wide={wide}, count={count}, tile {i}: y {} != {expected_y}",
                    pos.y
                );
            }
        }
    }
}

/// #178: DrivePicker popup stays within the window as seen even with long drive models,
/// and an unscanned/scanning drive renders its Used+Free donut, rows, and Scan/Cancel button.
#[test]
fn disk_picker_and_unscanned_layout() {
    use sebwatch_core::disk::Mount;
    let (shot, ui) = sample_window();
    let g: u64 = 1 << 30;
    let drives = vec![
        Mount {
            path: "/".into(),
            label: "SAMSUNG MZVL21T0HCLR-00B00".into(),
            used: 758 * g,
            total: 951 * g,
            id: 1,
        },
        Mount {
            path: "/mnt/Storage".into(),
            label: "J.ZAO KP SERIES 2TB SSD".into(),
            used: 1268 * g,
            total: 1907 * g,
            id: 2,
        },
        Mount {
            path: "/mnt/Archive".into(),
            label: "Western Digital WD_BLACK SN850X NVMe SSD With Very Long Name".into(),
            used: 2400 * g,
            total: 3600 * g,
            id: 3,
        },
    ];
    crate::DISK.set(Default::default());
    crate::DISK.with_borrow_mut(|d| {
        d.set_drives(drives.clone());
    });
    crate::setup_pages(&ui, 0, drives.clone(), None, |_| {});
    ui.set_page(2);
    crate::show_disk(&ui);

    // Unscanned idle state: Scan button, Used + Free rows, centre text.
    shot.render();
    assert_eq!(ui.get_disk().centre_size, "758.0 GB");
    assert_eq!(ui.get_disk().centre_name, "used");
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "Scan")
            .any(|e| e.accessible_role() == Some(AccessibleRole::Button)),
        "unscanned drive offers Scan button"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "Used, 758.0 GB, 80%")
            .next()
            .is_some(),
        "Used row shown for unscanned drive"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "Free, 193.0 GB, 20%")
            .next()
            .is_some(),
        "Free row shown for unscanned drive"
    );

    // DrivePicker popup stays strictly inside the visible window (clear of SebChat's shadow).
    let drop = ui.global::<WindowFrame>().get_drop();
    let _ = drop;
    for (choice, width, height) in [
        (ThemeChoice::Light, 1000u32, 844u32),
        (ThemeChoice::Light, 760, 480),
        (ThemeChoice::Sebchat, 1000, 844),
        (ThemeChoice::Sebchat, 760, 480),
    ] {
        ui.global::<Theme>().set_choice(choice);
        let d = ui.global::<WindowFrame>().get_drop() as u32;
        let at = Shot {
            width: width + d,
            height: height + d,
            now: shot.now.clone(),
            window: shot.window.clone(),
        };
        at.window.set_size(PhysicalSize::new(at.width, at.height));
        let closed = at.render();
        let picker = ElementHandle::find_by_accessible_label(&ui, "Drive")
            .find(|e| e.accessible_role() == Some(AccessibleRole::Combobox))
            .expect("the Drive picker");
        let (x, y) = middle(&picker);
        at.pointer(x, y, true);
        let open = at.render();
        let changed_xs: Vec<u32> = (0..open.len())
            .filter(|&i| open[i] != closed[i])
            .map(|i| i as u32 % at.width)
            .collect();
        assert!(!changed_xs.is_empty(), "{choice:?} {width}: popup opened");
        let max_x = *changed_xs.iter().max().unwrap();
        // Keep clear of SebChat's 9 px drop shadow (width is the window as seen).
        assert!(
            max_x < width,
            "{choice:?} {width}×{height}: DrivePicker popup spilled to x={max_x} (seen width {width})"
        );
        at.tap(Key::Escape);
        at.render();
    }

    // Clicking a drive row selects that drive AND closes the popup.
    ui.on_drive_chosen({
        let weak = ui.as_weak();
        move |i| {
            let ui = weak.unwrap();
            if let Some(d) = ui.get_disk().drives.row_data(i as usize) {
                let path = std::path::PathBuf::from(d.path.as_str());
                crate::DISK.with_borrow_mut(|disk| disk.choose(&path));
                crate::show_disk(&ui);
            }
        }
    });
    ui.global::<Theme>().set_choice(ThemeChoice::Light);
    shot.window.set_size(PhysicalSize::new(1000, 844));
    shot.render();
    let picker = ElementHandle::find_by_accessible_label(&ui, "Drive")
        .find(|e| e.accessible_role() == Some(AccessibleRole::Combobox))
        .expect("the Drive picker");
    let (p_pos, p_size) = (picker.absolute_position(), picker.size());
    let (px, py) = middle(&picker);
    shot.pointer(px, py, true);
    let open = shot.render();
    // Click the second row (y = picker bottom + 2px gap + 4px pad + 28px + 14px).
    shot.pointer(
        p_pos.x + 40.0,
        p_pos.y + p_size.height + 2.0 + 4.0 + 42.0,
        true,
    );
    let after_pick = shot.render();
    assert_eq!(ui.get_disk().drive, 1, "clicking row 1 switches to drive 1");
    // Popup closed: pixels differ from open state and Escape changes nothing.
    assert_ne!(open, after_pick);
    shot.tap(Key::Escape);
    assert_eq!(
        after_pick,
        shot.render(),
        "picking a drive row closes the DrivePicker popup"
    );

    // Long drive list in a short 480px window clamps height and top y cleanly inside the viewport.
    let many: Vec<Mount> = (0..20)
        .map(|i| Mount {
            path: format!("/mnt/disk-{i}").into(),
            label: format!("Drive Model {i}"),
            used: 100 * g,
            total: 500 * g,
            id: 100 + i as u64,
        })
        .collect();
    crate::DISK.with_borrow_mut(|d| d.set_drives(many));
    crate::show_disk(&ui);
    let short = Shot {
        width: 760,
        height: 480,
        now: shot.now.clone(),
        window: shot.window.clone(),
    };
    short.window.set_size(PhysicalSize::new(760, 480));
    let closed_short = short.render();
    let picker = ElementHandle::find_by_accessible_label(&ui, "Drive")
        .find(|e| e.accessible_role() == Some(AccessibleRole::Combobox))
        .expect("the Drive picker");
    let (px, py) = middle(&picker);
    short.pointer(px, py, true);
    let open_short = short.render();
    let changed_ys: Vec<u32> = (0..open_short.len())
        .filter(|&i| open_short[i] != closed_short[i])
        .map(|i| i as u32 / short.width)
        .collect();
    assert!(!changed_ys.is_empty(), "tall drive list popup opened");
    let min_y = *changed_ys.iter().min().unwrap();
    let max_y = *changed_ys.iter().max().unwrap();
    assert!(
        min_y >= 1 && max_y < short.height,
        "tall DrivePicker popup stayed inside 480px viewport (y={min_y}..={max_y})"
    );
    short.tap(Key::Escape);
    short.render();

    // Restore original drives cleanly for the scanning state check.
    crate::DISK.set(Default::default());
    crate::DISK.with_borrow_mut(|d| d.set_drives(drives));
    crate::show_disk(&ui);
    shot.window.set_size(PhysicalSize::new(1000, 844));
    shot.render();

    // Scanning state: Cancel button and live progress bar/text, keeping Used + Free rows.
    crate::DISK.with_borrow_mut(|d| {
        if let Some(job) = d.start(crate::disk::Ask::IfOld, std::time::SystemTime::now()) {
            job.progress
                .files
                .store(42_100, std::sync::atomic::Ordering::Relaxed);
            job.progress
                .bytes
                .store(128 * g, std::sync::atomic::Ordering::Relaxed);
        }
    });
    crate::show_disk(&ui);
    shot.render();
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "Cancel")
            .any(|e| e.accessible_role() == Some(AccessibleRole::Button)),
        "scanning drive offers Cancel button"
    );
    assert!(
        ui.get_disk()
            .progress_text
            .contains("42,100 files, 128.0 GB so far"),
        "got {}",
        ui.get_disk().progress_text
    );
}

/// #180: cyclic slot recycling keeps non-recycled `RowView` slots at identical row indices across
/// scroll steps, and renders every row accurately from top to middle to very bottom for both small
/// lists (5 rows) and large lists (200+ rows including taller rows with `about` details).
#[test]
fn cyclic_slot_recycling_and_custom_scrollbars() {
    let (shot, ui) = sample_window();
    let app_items = |ui: &MainWindow| -> Vec<(ElementHandle, usize, String, f32, f32)> {
        let list = ElementHandle::find_by_accessible_label(ui, "Apps")
            .find(|e| e.accessible_role() == Some(AccessibleRole::List))
            .expect("Apps list");
        list.query_descendants()
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all()
            .into_iter()
            .map(|e| {
                let (p, s) = (e.absolute_position(), e.size());
                let idx = e.accessible_item_index().unwrap();
                let label: String = e.accessible_label().unwrap_or_default().into();
                (e, idx, label, p.y, s.height)
            })
            .collect()
    };

    // 1. Small list (5 rows): every row is present at its exact slot, no overflow or missing rows.
    let mut small = crate::sample::snapshot();
    small.apps.truncate(5);
    crate::present(&ui, small);
    shot.render();
    let rows = ui.get_rows();
    assert!(rows.row_count() >= 5);
    let items = app_items(&ui);
    assert_eq!(items.len(), rows.row_count());
    for (slot, (_, idx, label, _, _)) in items.iter().enumerate() {
        assert_eq!(*idx, slot);
        let row = rows.row_data(slot).unwrap();
        let expected = if row.detail.is_empty() {
            row.name.to_string()
        } else {
            format!("{} {}", row.name, row.detail)
        };
        assert_eq!(*label, expected);
    }

    // 2. Large list (200+ processes with `about` details): scroll step-by-step from top through
    // middle to the very bottom, verifying cyclic slot reuse keeps non-recycled `RowView` instances
    // bound to their exact row indices across scroll steps.
    let mut large = crate::sample::snapshot();
    large.apps[1].parts = (0..220)
        .map(|i| crate::model::Part {
            group: None,
            name: format!("worker-{i:03}"),
            detail: format!("{}", 1000 + i),
            start: 0,
            about: if i % 2 == 0 {
                crate::model::ProcessAbout {
                    owner: Some("tony".into()),
                    started: Some("09:00".into()),
                    args: Some(format!("/usr/bin/worker --id {i}")),
                }
            } else {
                crate::model::ProcessAbout::default()
            },
            ram: Some((50 - (i % 40) as u64) << 20),
            swap: Some(0),
            cpu: 0.0,
            disk_per_s: None,
            net_per_s: Some((0, 0)),
        })
        .collect();
    crate::present(&ui, large);
    toggle(&ui, "Android emulator");
    shot.render();

    let total = ui.get_rows().row_count();
    assert!(total > 220, "expected 220+ rows, got {total}");

    let view = ElementHandle::find_by_element_id(&ui, "Table::view")
        .next()
        .expect("Table::view");
    let (vpos, vsize) = (view.absolute_position(), view.size());
    let scroll_instant = |delta_y: f32| {
        shot.window.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(vpos.x + 120.0, vpos.y + vsize.height / 2.0),
            delta_x: 0.0,
            delta_y,
        });
        // Wait past Flickable's 180 ms wheel deceleration so the scroll settles cleanly.
        shot.wait(Duration::from_millis(300));
        shot.render();
    };

    // Baseline at top: visible rows start at 0.
    let mut prev = app_items(&ui);
    assert!(
        prev.len() < total,
        "virtualized: {} visible for {total}",
        prev.len()
    );
    assert!(prev.iter().any(|(_, i, _, _, _)| *i == 0));

    // Scroll down in ~2-row steps: for every row that stays visible across a scroll step, the
    // exact same `RowView` handle from BEFORE the scroll must still report that same row index
    // and label (proving cyclic slot reuse — zero rebinding of surviving rows!).
    let mut verified_stable_rows = 0usize;
    let mut saw_scroll_advance = false;
    for _ in 0..10 {
        let prev_top = prev.iter().map(|(_, i, _, _, _)| *i).min().unwrap();
        scroll_instant(-60.0);
        let cur = app_items(&ui);
        let cur_indices: std::collections::HashSet<usize> =
            cur.iter().map(|(_, i, _, _, _)| *i).collect();
        let cur_top = *cur_indices.iter().min().unwrap();
        if cur_top > prev_top {
            saw_scroll_advance = true;
        }
        // Every visible row is valid and in bounds.
        for (_, idx, label, _, _) in &cur {
            assert!(*idx < total, "row index {idx} out of range ({total})");
            let row = ui.get_rows().row_data(*idx).unwrap();
            let expected = if row.detail.is_empty() {
                row.name.to_string()
            } else {
                format!("{} {}", row.name, row.detail)
            };
            assert_eq!(label, &expected);
        }
        // Surviving handles keep the EXACT same `RowView` slot -> same `accessible_item_index`!
        for (handle, idx, label, _, _) in &prev {
            if cur_indices.contains(idx) {
                assert_eq!(
                    handle.accessible_item_index(),
                    Some(*idx),
                    "RowView handle for row {idx} was shifted instead of cyclically recycled"
                );
                assert_eq!(
                    handle.accessible_label().as_deref(),
                    Some(label.as_str()),
                    "RowView handle for row {idx} rebound its label"
                );
                verified_stable_rows += 1;
            }
        }
        prev = cur;
    }
    assert!(
        saw_scroll_advance,
        "scrolling should advance the visible window"
    );
    assert!(
        verified_stable_rows >= 20,
        "expected many surviving rows to keep their exact RowView slot, got {verified_stable_rows}"
    );

    // Scroll to the very bottom and confirm the last row (`total - 1`) is rendered cleanly inside
    // `view`, completely above the horizontal scrollbar strip.
    scroll_instant(-100_000.0);
    let bottom = app_items(&ui);
    let bottom_last = bottom
        .iter()
        .find(|(_, i, _, _, _)| *i == total - 1)
        .expect("last row rendered at bottom");
    assert!(
        bottom_last.3 + bottom_last.4 <= vpos.y + vsize.height + 1.0,
        "last row bottom {} should stay above horizontal scrollbar (view bottom {})",
        bottom_last.3 + bottom_last.4,
        vpos.y + vsize.height
    );

    // Drag the vertical scrollbar thumb back up to the top and verify row 0 returns.
    let vbar_x = vpos.x + vsize.width + 6.0;
    let thumb_bottom_y = vpos.y + vsize.height - 16.0;
    shot.window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(vbar_x, thumb_bottom_y),
    });
    shot.window.dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(vbar_x, thumb_bottom_y),
        button: PointerEventButton::Left,
    });
    shot.window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(vbar_x, vpos.y + 4.0),
    });
    shot.window.dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(vbar_x, vpos.y + 4.0),
        button: PointerEventButton::Left,
    });
    shot.render();
    let back_top = app_items(&ui);
    assert!(
        back_top.iter().any(|(_, i, _, _, _)| *i == 0),
        "dragging vertical scrollbar thumb to top restores row 0"
    );

    // Clicking the vertical scrollbar track below the thumb pages down cleanly.
    let track_lower_y = vpos.y + vsize.height - 20.0;
    shot.pointer(vbar_x, track_lower_y, true);
    shot.render();
    let paged = app_items(&ui);
    let paged_top = paged.iter().map(|(_, i, _, _, _)| *i).min().unwrap();
    assert!(
        paged_top > 0,
        "clicking vertical scrollbar track below thumb should page down (top={paged_top})"
    );

    // Regression: scroll the 220+ row list all the way to the bottom, then collapse and shrink it
    // down to 5 rows. `view.content-y` must snap back to 0 so all 5 rows are visible inside the
    // viewport rather than leaving a blank viewport stuck past the new content height.
    scroll_instant(-100_000.0);
    let bottom_check = app_items(&ui);
    assert!(
        bottom_check.iter().any(|(_, i, _, _, _)| *i == total - 1),
        "scrolled to bottom before shrinking"
    );
    toggle(&ui, "Android emulator");
    let mut shrunk = crate::sample::snapshot();
    shrunk.apps.truncate(5);
    shrunk.closed = Default::default();
    crate::present(&ui, shrunk);
    shot.render();
    let shrunk_count = ui.get_rows().row_count();
    assert_eq!(shrunk_count, 5, "expected exactly 5 rows after shrink");
    let after_shrink = app_items(&ui);
    assert_eq!(
        after_shrink.len(),
        5,
        "all 5 rows must be visible after shrinking from bottom scroll, got {}",
        after_shrink.len()
    );
    let first_y = after_shrink
        .iter()
        .find(|(_, i, _, _, _)| *i == 0)
        .expect("row 0 visible")
        .3;
    assert!(
        (first_y - vpos.y).abs() < 1.0,
        "viewport must snap back to top (row 0 y={first_y}, view top={})",
        vpos.y
    );
    for (_, idx, _, y, h) in &after_shrink {
        assert!(
            *y >= vpos.y - 0.5 && *y + *h <= vpos.y + vsize.height + 0.5,
            "row {idx} ({y}..{}) outside viewport ({}..{})",
            y + h,
            vpos.y,
            vpos.y + vsize.height
        );
    }
}

/// The sample without the network helper: Download and Upload hidden.
fn no_net() -> crate::model::Snapshot {
    let mut s = crate::sample::snapshot();
    s.net = None;
    for app in &mut s.apps {
        app.net_per_s = None;
    }
    s
}

/// #181: live language switching updates every UI surface immediately without restarting, menu
/// keyboard navigation steps cleanly across Theme -> Language -> Shortcut -> Version -> Network,
/// and a full menu in a short 480 px window stays inside the visible viewport.
#[test]
fn language_switcher_live_update_and_short_menu_fit() {
    let (shot, ui) = sample_window();
    let weak = ui.as_weak();
    ui.on_language_chosen(move |choice| {
        if let Some(window) = weak.upgrade() {
            crate::apply_language(&window, choice);
        }
    });
    let (mut mount, mut scan) = crate::disk::tests::sample();
    (mount.used, scan.used) = (552 << 30, 552 << 30);
    crate::DISK.set(Default::default());
    crate::DISK.with_borrow_mut(|d| {
        d.set_drives(vec![mount.clone()]);
        d.add("/".into(), scan);
    });
    crate::setup_pages(&ui, 0, vec![mount], None, |_| {});
    let shortcut = ui.global::<Shortcut>();
    shortcut.set_shown(true);
    shortcut.set_keys("Win+Esc".into());
    let updates = ui.global::<Updates>();
    updates.set_running("0.3.0".into());
    updates.set_state(UpdateState::Current);
    updates.set_status("Up to date".into());
    let helper = ui.global::<NetHelper>();
    helper.set_bundled("0.3.0".into());
    helper.set_running("0.3.0".into());
    shot.render();

    // Open menu, press Home (Theme: System = 0), then 6× DownArrow to Language: 简体中文 (index 6).
    let open_menu = |label: &str| {
        let button = ElementHandle::find_by_accessible_label(&ui, label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .unwrap_or_else(|| panic!("menu button {label:?}"));
        let (x, y) = middle(&button);
        shot.pointer(x, y, true);
    };
    open_menu("Menu");
    shot.tap(Key::Home);
    for _ in 0..6 {
        shot.tap(Key::DownArrow);
    }
    shot.tap(Key::Return);
    shot.render();

    // Entire live UI switched to Simplified Chinese.
    assert_eq!(ui.global::<L10n>().get_choice(), LanguageChoice::ZhCn);
    assert!(ui.global::<L10n>().get_cjk());
    assert_eq!(ui.get_memory().title, "内存");
    assert_eq!(ui.get_swap().title, "交换空间");
    assert_eq!(ui.get_tiles().row_data(2).unwrap().name, "磁盘");
    assert_eq!(ui.get_tiles().row_data(3).unwrap().name, "网络");
    assert_eq!(ui.get_tiles().row_data(3).unwrap().unit, "下载");
    assert_eq!(ui.get_tiles().row_data(3).unwrap().unit2, "上传");
    assert_eq!(ui.global::<Updates>().get_status(), "已是最新");
    assert_eq!(ui.get_disk().centre_name, "已用");
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "内存")
            .any(|e| e.accessible_role() == Some(AccessibleRole::Tab)),
        "RAM tab translated to 内存"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "显存")
            .any(|e| e.accessible_role() == Some(AccessibleRole::Tab)),
        "VRAM tab translated to 显存"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "磁盘")
            .any(|e| e.accessible_role() == Some(AccessibleRole::Tab)),
        "Disk tab translated to 磁盘"
    );

    // Reopen menu (now labelled "菜单") and switch back to English (index 5 = Home + 5× Down).
    open_menu("菜单");
    shot.tap(Key::Home);
    for _ in 0..5 {
        shot.tap(Key::DownArrow);
    }
    shot.tap(Key::Return);
    shot.render();
    assert_eq!(ui.global::<L10n>().get_choice(), LanguageChoice::English);
    assert!(!ui.global::<L10n>().get_cjk());
    assert_eq!(ui.get_memory().title, "Memory");
    assert_eq!(ui.get_tiles().row_data(2).unwrap().name, "Disk");
    assert_eq!(ui.global::<Updates>().get_status(), "Up to date");

    // In a short 760×480 window with every menu section visible (Theme + Language + Shortcut +
    // Version + Network + Update button), the menu caps its height and never spills past the
    // visible window bottom (clear of SebChat's shadow too).
    updates.set_state(UpdateState::Available);
    updates.set_latest("0.4.0".into());
    updates.set_status("0.4.0 is out".into());
    helper.set_running("".into());
    for choice in [ThemeChoice::Light, ThemeChoice::Sebchat] {
        ui.global::<Theme>().set_choice(choice);
        let drop = ui.global::<WindowFrame>().get_drop() as u32;
        let short = Shot {
            width: 760 + drop,
            height: 480 + drop,
            now: shot.now.clone(),
            window: shot.window.clone(),
        };
        short
            .window
            .set_size(PhysicalSize::new(short.width, short.height));
        let closed = short.render();
        let button = ElementHandle::find_by_accessible_label(&ui, "Menu")
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .expect("Menu button");
        let (x, y) = middle(&button);
        short.pointer(x, y, true);
        let open = short.render();
        let changed_ys: Vec<u32> = (0..open.len())
            .filter(|&i| open[i] != closed[i])
            .map(|i| i as u32 / short.width)
            .collect();
        assert!(!changed_ys.is_empty(), "{choice:?}: short menu opened");
        let max_y = *changed_ys.iter().max().unwrap();
        assert!(
            max_y < 480,
            "{choice:?}: menu overflowed 480 px window (max_y={max_y})"
        );
        // Navigate down with arrow keys across Shortcut, Version, and Network so `reveal-item`
        // scrolls lower sections into the clamped popup viewport, then Home back to the top.
        let scroll = ElementHandle::find_by_element_id(&ui, "MenuButton::menu-scroll")
            .next()
            .expect("menu-scroll Flickable");
        let (view_top, view_bottom) = (
            scroll.absolute_position().y,
            scroll.absolute_position().y + scroll.size().height,
        );
        let try_item = |label: &str| {
            scroll
                .query_descendants()
                .find_all()
                .into_iter()
                .find(|e| e.accessible_label().as_deref() == Some(label))
        };
        let in_viewport = |label: &str| {
            let Some(el) = try_item(label) else {
                return (false, 0.0, 0.0);
            };
            let top = el.absolute_position().y;
            let bottom = top + el.size().height;
            (
                top >= view_top - 1.0 && bottom <= view_bottom + 1.0,
                top,
                bottom,
            )
        };
        // Start from index 0: Network's "Enable…" starts clipped below the short popup's viewport.
        short.tap(Key::Home);
        short.render();
        let (vis_before, _, enable_bottom_before) = in_viewport("Enable…");
        assert!(
            !vis_before,
            "{choice:?}: Enable… should start clipped below short menu (bottom={enable_bottom_before}, view_bottom={view_bottom})"
        );
        // 7 Down arrows reach Shortcut's "Change shortcut…"; keep stepping into Version and
        // Network (4 Theme + 3 Language + 2 Shortcut + 4 Version + 1 Network = 14 items).
        for _ in 0..7 {
            short.tap(Key::DownArrow);
        }
        short.render();
        let (vis_shortcut, top, bottom) = in_viewport("Change shortcut…");
        assert!(
            vis_shortcut,
            "{choice:?}: Change shortcut… should scroll into view ({top}..{bottom} vs {view_top}..{view_bottom})"
        );
        for _ in 0..5 {
            short.tap(Key::DownArrow);
        }
        short.render();
        let (vis_version, top, bottom) = in_viewport("Check automatically");
        assert!(
            vis_version,
            "{choice:?}: Check automatically should scroll into view ({top}..{bottom} vs {view_top}..{view_bottom})"
        );
        short.tap(Key::DownArrow);
        let scrolled = short.render();
        let (vis_network, top, bottom) = in_viewport("Enable…");
        assert!(
            vis_network,
            "{choice:?}: Enable… should scroll into view ({top}..{bottom} vs {view_top}..{view_bottom})"
        );
        assert_ne!(
            open, scrolled,
            "{choice:?}: scrolling into Network must update rendered popup pixels"
        );
        // Home scrolls back to the top (Theme's first item visible again).
        short.tap(Key::Home);
        short.render();
        let (vis_top, top, bottom) = in_viewport("System");
        assert!(
            vis_top,
            "{choice:?}: Home should scroll System back into view ({top}..{bottom} vs {view_top}..{view_bottom})"
        );
        short.tap(Key::Escape);
        short.render();
    }
}

/// Renders the 7 Simplified Chinese & English visual verification PNGs for issue #181 into
/// `SEBWATCH_SHOTS`.
#[test]
#[ignore = "writes PNG files; run with SEBWATCH_SHOTS=<dir>"]
fn language_screenshots() {
    let dir = std::path::PathBuf::from(
        std::env::var("SEBWATCH_SHOTS").expect("SEBWATCH_SHOTS names the output folder"),
    );
    std::fs::create_dir_all(&dir).unwrap();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let now = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Offscreen {
        window: window.clone(),
        now: now.clone(),
    }))
    .unwrap();

    let ui = MainWindow::new().unwrap();
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    crate::setup(
        &ui,
        crate::sample::snapshot(),
        Default::default(),
        sample_system(),
        |_| {},
        |_| {},
        |_| {},
    );
    let began = crate::sample::clock();
    for reading in crate::sample::minute(crate::sample::snapshot, began) {
        crate::present(&ui, reading);
    }
    let (mut mount, mut scan) = crate::disk::tests::sample();
    (mount.used, scan.used) = (552 << 30, 552 << 30);
    crate::DISK.set(Default::default());
    crate::DISK.with_borrow_mut(|d| {
        d.set_drives(vec![mount.clone()]);
        d.add("/".into(), scan);
    });
    crate::setup_pages(&ui, 0, vec![mount], None, |_| {});

    let shortcut = ui.global::<Shortcut>();
    shortcut.set_shown(true);
    shortcut.set_keys("Win+Esc".into());
    let updates = ui.global::<Updates>();
    updates.set_running(env!("CARGO_PKG_VERSION").into());
    updates.set_state(UpdateState::Current);
    let helper = ui.global::<NetHelper>();
    helper.set_bundled(env!("CARGO_PKG_VERSION").into());
    helper.set_running(env!("CARGO_PKG_VERSION").into());

    ui.show().unwrap();

    let resize = |choice: ThemeChoice| -> Shot {
        ui.global::<Theme>().set_choice(choice);
        let drop = ui.global::<WindowFrame>().get_drop() as u32;
        let shot = Shot {
            window: window.clone(),
            now: now.clone(),
            width: 1000 + drop,
            height: 844 + drop,
        };
        window.set_size(PhysicalSize::new(shot.width, shot.height));
        shot
    };

    // Switch to Simplified Chinese and render all Chinese views.
    crate::apply_language(&ui, LanguageChoice::ZhCn);

    // 1. zh-overview-sebchat.png
    let shot = resize(ThemeChoice::Sebchat);
    ui.set_page(0);
    shot.save(&shot.render(), &dir.join("zh-overview-sebchat.png"));

    // 2. zh-vram-sebchat.png
    ui.set_page(1);
    shot.save(&shot.render(), &dir.join("zh-vram-sebchat.png"));

    // 3. zh-disk-sebchat.png
    ui.set_page(2);
    crate::show_disk(&ui);
    shot.save(&shot.render(), &dir.join("zh-disk-sebchat.png"));

    // 4. zh-menu-sebchat.png
    ui.set_page(0);
    shot.render();
    let click_menu = |s: &Shot, label: &str| {
        let button = ElementHandle::find_by_accessible_label(&ui, label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .unwrap_or_else(|| panic!("menu button {label:?}"));
        let (x, y) = middle(&button);
        s.pointer(x, y, true);
    };
    click_menu(&shot, "菜单");
    shot.save(&shot.render(), &dir.join("zh-menu-sebchat.png"));
    shot.tap(Key::Escape);
    shot.render();

    // 5. zh-overview-light.png & 6. zh-menu-light.png
    let shot = resize(ThemeChoice::Light);
    ui.set_page(0);
    shot.save(&shot.render(), &dir.join("zh-overview-light.png"));
    click_menu(&shot, "菜单");
    shot.save(&shot.render(), &dir.join("zh-menu-light.png"));
    shot.tap(Key::Escape);
    shot.render();

    // 7. en-overview-sebchat.png & en-menu-sebchat.png (English overview + menu)
    crate::apply_language(&ui, LanguageChoice::English);
    let shot = resize(ThemeChoice::Sebchat);
    ui.set_page(0);
    shot.save(&shot.render(), &dir.join("en-overview-sebchat.png"));
    click_menu(&shot, "Menu");
    shot.save(&shot.render(), &dir.join("en-menu-sebchat.png"));
    shot.tap(Key::Escape);
    ui.hide().unwrap();
}

/// Renders every step of the SebChat/Picnic setup wizard (plus Dark, Light, and Chinese previews)
/// offscreen to `$SEBWATCH_SCREENSHOTS` for visual inspection.
#[test]
#[ignore = "run with SEBWATCH_SCREENSHOTS=<dir> cargo test -p sebwatch --bin sebwatch screenshots::setup_screenshots -- --ignored --exact"]
fn setup_screenshots() {
    let dir = std::path::PathBuf::from(
        std::env::var("SEBWATCH_SCREENSHOTS").unwrap_or_else(|_| "target/screenshots".into()),
    );
    std::fs::create_dir_all(&dir).unwrap();

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let now = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Offscreen {
        window: window.clone(),
        now: now.clone(),
    }))
    .unwrap();

    let ui = crate::SetupWindow::new().unwrap();
    let art = ui.global::<crate::Art>();
    art.set_cloth(crate::art::cloth());
    art.set_hatch(crate::art::hatch());
    ui.global::<Theme>().set_windows(false);
    ui.global::<Theme>().set_desktop_dark(true);
    crate::i18n::apply_setup_resolved(&ui, LanguageChoice::English, crate::i18n::Language::En);

    let state = ui.global::<crate::SetupState>();
    state.set_version(env!("CARGO_PKG_VERSION").into());
    state.set_first_step(0);
    state.set_theme_choice(ThemeChoice::Sebchat);
    state.set_language_choice(LanguageChoice::System);
    state.set_shortcut_on(true);
    state.set_shortcut_keys("Win+Esc".into());
    state.set_helper_on(true);
    state.set_auto_update(true);
    state.set_open_app(true);

    ui.show().unwrap();

    let resize = |choice: ThemeChoice| {
        ui.global::<Theme>().set_choice(choice);
        state.set_theme_choice(choice);
        let drop = ui.global::<WindowFrame>().get_drop() as u32;
        let shot = Shot {
            window: window.clone(),
            now: now.clone(),
            width: 600 + drop,
            height: 550 + drop,
        };
        window.set_size(PhysicalSize::new(shot.width, shot.height));
        shot
    };

    // 1. Welcome (SebChat)
    let shot = resize(ThemeChoice::Sebchat);
    state.set_step(0);
    shot.save(&shot.render(), &dir.join("setup-0-welcome.png"));

    // 2. Installing (SebChat)
    state.set_step(1);
    state.set_install_phase(0);
    shot.save(&shot.render(), &dir.join("setup-1-installing.png"));

    // 3. Common settings (SebChat, English)
    state.set_step(2);
    shot.save(&shot.render(), &dir.join("setup-2-common-sebchat.png"));

    // 4. Common settings (Dark, English)
    let shot_dark = resize(ThemeChoice::Dark);
    shot_dark.save(&shot_dark.render(), &dir.join("setup-2-common-dark.png"));

    // 5. Common settings (Light, English)
    let shot_light = resize(ThemeChoice::Light);
    shot_light.save(&shot_light.render(), &dir.join("setup-2-common-light.png"));

    // 6. Common settings (SebChat, Simplified Chinese)
    let shot = resize(ThemeChoice::Sebchat);
    crate::i18n::apply_setup_resolved(&ui, LanguageChoice::ZhCn, crate::i18n::Language::ZhCn);
    state.set_language_choice(LanguageChoice::ZhCn);
    shot.save(&shot.render(), &dir.join("setup-2-common-zh.png"));

    // 7. Ready - all checks OK (SebChat, English)
    crate::i18n::apply_setup_resolved(&ui, LanguageChoice::English, crate::i18n::Language::En);
    state.set_language_choice(LanguageChoice::English);
    state.set_step(3);
    state.set_ready(true);
    state.set_ready_checks(
        Rc::new(slint::VecModel::from(vec![
            crate::SetupCheck {
                kind: 0,
                ok: true,
                text: "Network helper is running".into(),
                action: "".into(),
            },
            crate::SetupCheck {
                kind: 1,
                ok: true,
                text: "Global shortcut (Win+Esc) is ready".into(),
                action: "".into(),
            },
        ]))
        .into(),
    );
    shot.save(&shot.render(), &dir.join("setup-3-ready.png"));

    // 8. Ready - one check needs attention (SebChat, English)
    state.set_ready(false);
    state.set_ready_checks(
        Rc::new(slint::VecModel::from(vec![
            crate::SetupCheck {
                kind: 0,
                ok: false,
                text: "Network helper isn't running yet".into(),
                action: "Start".into(),
            },
            crate::SetupCheck {
                kind: 1,
                ok: true,
                text: "Global shortcut (Win+Esc) is ready".into(),
                action: "".into(),
            },
        ]))
        .into(),
    );
    shot.save(&shot.render(), &dir.join("setup-3-ready-fix.png"));

    ui.hide().unwrap();
}
