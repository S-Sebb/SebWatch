//! The window's own frame (#98): what the system's frame would do for the title bar and the
//! edges, through winit. As SebChat's PC app does it (`pc/src/ui.rs`, `decorate`).

use std::time::Duration;

use slint::platform::{PointerEventButton, WindowEvent};
use slint::winit_030::winit::dpi::PhysicalPosition;
use slint::winit_030::winit::event::WindowEvent as WinitEvent;
use slint::winit_030::winit::window::{ResizeDirection, Window};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, LogicalPosition, Weak};

use crate::{MainWindow, WindowFrame};

pub fn decorate(window: &MainWindow) {
    let frame = window.global::<WindowFrame>();
    let weak = window.as_weak();
    frame.on_drag(move || {
        winit(&weak, |window| drop(window.drag_window()));
        released(&weak);
    });
    let weak = window.as_weak();
    frame.on_resize(move |direction| {
        let direction = match direction.as_str() {
            "n" => ResizeDirection::North,
            "s" => ResizeDirection::South,
            "e" => ResizeDirection::East,
            "w" => ResizeDirection::West,
            "ne" => ResizeDirection::NorthEast,
            "nw" => ResizeDirection::NorthWest,
            "se" => ResizeDirection::SouthEast,
            _ => ResizeDirection::SouthWest,
        };
        winit(&weak, |window| drop(window.drag_resize_window(direction)));
        released(&weak);
    });
    let weak = window.as_weak();
    // Straight to winit: Slint skips a minimise while it still thinks the window minimised, and
    // after the compositor restores it (a second start raising it) winit can't tell Slint so.
    frame.on_minimize(move || winit(&weak, |window| window.set_minimized(true)));
    let weak = window.as_weak();
    frame.on_maximize(move || {
        with(&weak, |window| {
            let window = window.window();
            window.set_maximized(!window.is_maximized());
        })
    });
    // As the system's close button: saves the size on the way (`on_close_requested`).
    let weak = window.as_weak();
    frame.on_close(move || {
        with(&weak, |window| {
            window.window().dispatch_event(WindowEvent::CloseRequested)
        })
    });
    let weak = window.as_weak();
    frame.on_window_menu(move |x, y| {
        with(&weak, |component| {
            let at = LogicalPosition::new(x, y).to_physical(component.window().scale_factor());
            component.window().with_winit_window(|window| {
                window.show_window_menu(PhysicalPosition::new(at.x, at.y))
            });
        })
    });
    // Maximised by any means (the button, a double click, the compositor's keys or edges): the
    // shadow, outline and edges go.
    let weak = window.as_weak();
    // Winit's own state: Slint takes it over only after this event. Minimised, winit says not
    // maximised either way, so the flag stays.
    window.window().on_winit_window_event(move |window, event| {
        if let WinitEvent::Resized(_) = event {
            let state = window.with_winit_window(|window| {
                (window.is_minimized() != Some(true)).then(|| window.is_maximized())
            });
            if let Some(Some(maximized)) = state {
                with(&weak, |component| {
                    component.global::<WindowFrame>().set_maximized(maximized)
                });
            }
        }
        EventResult::Propagate
    });
}

fn winit(weak: &Weak<MainWindow>, act: impl FnOnce(&Window)) {
    with(weak, |component| {
        component.window().with_winit_window(act);
    });
}

fn with(weak: &Weak<MainWindow>, act: impl FnOnce(&MainWindow)) {
    if let Some(component) = weak.upgrade() {
        act(&component);
    }
}

// The compositor moves or resizes the window and keeps the button's release, so Slint would
// think the press never ended and send every later click to the title bar. The release goes
// outside the window, so it is not a click.
fn released(weak: &Weak<MainWindow>) {
    let weak = weak.clone();
    slint::Timer::single_shot(Duration::ZERO, move || {
        with(&weak, |component| {
            let position = LogicalPosition::new(-1.0, -1.0);
            let button = PointerEventButton::Left;
            component
                .window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
        })
    });
}
