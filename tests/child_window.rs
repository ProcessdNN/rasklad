#[path = "../src/ui/child_window.rs"]
mod child_window;

use child_window::ChildWindow;
#[cfg(windows)]
use eframe::egui;
use egui::{
    Context, Pos2, RawInput, Rect, ViewportCommand, ViewportEvent, ViewportId, ViewportInfo,
};

fn frame(
    ctx: &Context,
    window: &mut ChildWindow,
    minimized: bool,
    close: bool,
) -> Vec<ViewportCommand> {
    let child = ViewportId::from_hash_of("settings");
    let info = ViewportInfo {
        inner_rect: (!minimized).then(|| Rect::from_min_size(Pos2::ZERO, egui::vec2(326.0, 294.0))),
        minimized: Some(minimized),
        parent: Some(ViewportId::ROOT),
        events: if close {
            vec![ViewportEvent::Close]
        } else {
            Vec::new()
        },
        ..Default::default()
    };
    let mut input = RawInput {
        viewport_id: child,
        ..Default::default()
    };
    input.viewports.insert(child, info);

    let mut result = ctx.run(input, |ctx| {
        window.ready(ctx);
    });
    assert!(result
        .viewport_output
        .get(&ViewportId::ROOT)
        .is_none_or(|root| root.commands.is_empty()));
    result.viewport_output.remove(&child).unwrap().commands
}

fn show(ctx: &Context, window: &mut ChildWindow) {
    for _ in 0..2 {
        assert!(frame(ctx, window, false, false).is_empty());
        assert!(!window.shown);
    }
    assert_eq!(
        frame(ctx, window, false, false),
        [ViewportCommand::Visible(true)]
    );
    assert!(window.shown);
}

#[test]
fn repeat_focuses_only_the_existing_window_once() {
    let ctx = Context::default();
    let mut window = ChildWindow::default();
    show(&ctx, &mut window);
    window.request_focus();
    assert_eq!(
        frame(&ctx, &mut window, false, false),
        [ViewportCommand::Focus]
    );
    assert!(frame(&ctx, &mut window, false, false).is_empty());
}

#[test]
fn repeat_restores_a_minimized_window_before_focusing() {
    let ctx = Context::default();
    let mut window = ChildWindow::default();
    show(&ctx, &mut window);
    window.request_focus();
    assert_eq!(
        frame(&ctx, &mut window, true, false),
        [ViewportCommand::Minimized(false), ViewportCommand::Focus]
    );
}

#[test]
fn repeat_waits_for_a_window_still_opening() {
    let ctx = Context::default();
    let mut window = ChildWindow::default();
    assert!(frame(&ctx, &mut window, false, false).is_empty());
    window.request_focus();
    assert!(frame(&ctx, &mut window, false, false).is_empty());
    assert_eq!(
        frame(&ctx, &mut window, false, false),
        [ViewportCommand::Visible(true), ViewportCommand::Focus]
    );
}

#[test]
fn closing_or_resetting_drops_the_pending_focus() {
    let ctx = Context::default();
    let mut window = ChildWindow::default();
    show(&ctx, &mut window);
    window.request_focus();
    assert!(frame(&ctx, &mut window, true, true).is_empty());
    assert!(frame(&ctx, &mut window, false, false).is_empty());

    window.request_focus();
    window.reset();
    show(&ctx, &mut window);
}

#[test]
fn embedded_child_does_not_focus_the_root_window() {
    let ctx = Context::default();
    let mut window = ChildWindow::default();
    show(&ctx, &mut window);
    window.request_focus();
    let output = ctx.run(RawInput::default(), |ctx| {
        assert!(window.ready(ctx));
    });
    assert!(output.viewport_output[&ViewportId::ROOT]
        .commands
        .is_empty());
}
