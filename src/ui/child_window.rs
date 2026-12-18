#[cfg(windows)]
use eframe::egui;

/// Keep a new viewport hidden until Windows has applied its initial size.
#[derive(Default)]
pub(super) struct ChildWindow {
    pub(super) shown: bool,
    polls: u32,
    focus_requested: bool,
}

impl ChildWindow {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn request_focus(&mut self) {
        self.focus_requested = true;
    }

    /// Take a few passes to reveal a new viewport, then leave its geometry alone.
    pub(super) fn ready(&mut self, ctx: &egui::Context) -> bool {
        if !self.shown {
            self.polls += 1;
            let mapped = ctx.input(|i| i.viewport().inner_rect).is_some();
            // Fall back if the backend never reports geometry.
            if (mapped && self.polls >= 3) || self.polls >= 30 {
                self.shown = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            } else {
                ctx.request_repaint();
                return false;
            }
        }

        // An embedded viewport shares the root window and cannot be raised separately.
        if std::mem::take(&mut self.focus_requested) && ctx.viewport_id() != egui::ViewportId::ROOT
        {
            let (close, minimized) = ctx.input(|i| {
                let viewport = i.viewport();
                (viewport.close_requested(), viewport.minimized == Some(true))
            });
            if !close {
                if minimized {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        true
    }
}
