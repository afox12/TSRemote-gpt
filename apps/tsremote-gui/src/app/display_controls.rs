//! Monitor selection and temporary desktop modes, independent of menu lifetime.
use super::*;

fn local_pixels(ctx: &egui::Context) -> Option<(u32, u32)> {
    // egui-winit reports the current monitor in points using pixels_per_point,
    // including Windows DPI and egui zoom. Multiplying recovers physical pixels.
    let size = ctx.input(|i| i.viewport().monitor_size)? * ctx.pixels_per_point();
    let pixels = (size.x.round() as u32, size.y.round() as u32);
    ((320..=16384).contains(&pixels.0) && (200..=16384).contains(&pixels.1)).then_some(pixels)
}

fn matching_mode(modes: &[DesktopMode], target: (u32, u32), hz: u32) -> Option<DesktopMode> {
    mode_for_resolution(modes, target.0, target.1, hz).or_else(|| {
        // Prefer aspect ratio, then area, so unsupported laptop modes use the
        // closest real mode rather than stretching a differently shaped screen.
        modes.iter().copied().min_by_key(|m| {
            let cross = (u64::from(m.width) * u64::from(target.1))
                .abs_diff(u64::from(target.0) * u64::from(m.height));
            let aspect = cross * 1_000_000 / (u64::from(m.height) * u64::from(target.1)).max(1);
            let area = (u64::from(m.width) * u64::from(m.height))
                .abs_diff(u64::from(target.0) * u64::from(target.1));
            (aspect, area, m.refresh_hz.abs_diff(hz))
        })
    })
}

impl App {
    pub(super) fn sync_local_display(&mut self, ctx: &egui::Context, viewing: &Viewing) {
        if !self.follow_local_display {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        let Some(target) = local_pixels(ctx) else {
            return;
        };
        let candidate = self
            .follow_candidate
            .get_or_insert((target, Instant::now()));
        if candidate.0 != target {
            *candidate = (target, Instant::now());
        }
        // Wait for a stable current_monitor while dragging across display edges.
        if candidate.1.elapsed() < Duration::from_millis(600) {
            return;
        }
        let key = (viewing.local_id, viewing.wanted_display, target.0, target.1);
        if self.follow_attempt == Some(key) {
            return;
        }
        let state = self.backend.read(|m| {
            m.desktop_state
                .as_ref()
                .filter(|(id, s)| *id == viewing.local_id && s.display == viewing.wanted_display)
                .map(|(_, s)| s.clone())
        });
        let Some(state) = state else {
            return;
        };
        let Some(mode) = matching_mode(&state.supported, target, state.current.refresh_hz) else {
            return;
        };
        self.follow_attempt = Some(key);
        if mode != state.current {
            self.backend.send(Command::ConfigureDesktop {
                local_id: viewing.local_id,
                display: state.display,
                mode: Some(mode),
                restore_mode: false,
                prevent_sleep: state.prevent_sleep,
            });
        }
        if (mode.width, mode.height) != target {
            self.backend.notify(false, format!("被控显示器不支持 {}×{}，已选择最接近的 {}×{}；精确匹配需要显示器或虚拟显示驱动支持。", target.0, target.1, mode.width, mode.height));
        }
    }

    pub(super) fn desktop_controls(&mut self, ui: &mut egui::Ui, viewing: &Viewing) {
        ui.strong("被控端显示设置");
        if viewing.displays.len() > 1 {
            ui.label("选择被控显示屏");
            for (index, display) in viewing.displays.iter().enumerate() {
                if ui
                    .radio(
                        viewing.wanted_display as usize == index,
                        format!(
                            "显示屏 {} · {}×{}{}",
                            index + 1,
                            display.width,
                            display.height,
                            if display.primary { " · 主屏" } else { "" }
                        ),
                    )
                    .clicked()
                {
                    self.release_remote_input(viewing.local_id);
                    self.follow_attempt = None;
                    self.backend.send(Command::SelectDisplay {
                        local_id: viewing.local_id,
                        display: index as u8,
                    });
                }
            }
            ui.separator();
        }
        let state = self.backend.read(|m| {
            m.desktop_state
                .as_ref()
                .filter(|(id, s)| *id == viewing.local_id && s.display == viewing.wanted_display)
                .map(|(_, s)| s.clone())
        });
        let Some(state) = state else {
            ui.small("等待被控端报告显示模式；请确认两端均为新版。");
            return;
        };
        let mut prevent_sleep = state.prevent_sleep;
        let sleep_changed = ui
            .checkbox(&mut prevent_sleep, "远控期间防止被控电脑休眠")
            .changed();
        let restore = ui
            .add_enabled(state.changed, egui::Button::new("恢复被控端原显示设置"))
            .clicked();
        if restore {
            self.follow_local_display = false;
            self.follow_attempt = None;
        }
        if sleep_changed || restore {
            self.release_remote_input(viewing.local_id);
            self.backend.send(Command::ConfigureDesktop {
                local_id: viewing.local_id,
                display: state.display,
                mode: None,
                restore_mode: restore,
                prevent_sleep,
            });
        }
        ui.small("视频帧率在“画质”中设置。");
        ui.separator();
        self.virtual_display_controls(ui, viewing);
    }

    fn virtual_display_controls(&mut self, ui: &mut egui::Ui, viewing: &Viewing) {
        let state = self.backend.read(|m| {
            m.host_devices_state
                .as_ref()
                .filter(|(id, _)| *id == viewing.local_id)
                .map(|(_, s)| s.clone())
        });
        ui.strong("虚拟显示屏");
        if ui
            .add_enabled(
                self.local_work.is_none(),
                egui::Button::new("安装虚拟显示驱动…"),
            )
            .on_hover_text("需要管理员授权；安装包会校验固定版本驱动的 SHA-256 和目录签名。")
            .clicked()
        {
            self.local_action(ui.ctx(), crate::local::install_virtual_display_driver);
        }
        let Some(state) = state else {
            ui.small("等待被控端报告虚拟屏能力…");
            return;
        };
        let mut enabled = state.virtual_display.is_some();
        if ui
            .add_enabled(
                state.virtual_display_available,
                egui::Checkbox::new(&mut enabled, "启用虚拟屏 · 匹配控制端屏幕"),
            )
            .changed()
        {
            let mode = local_pixels(ui.ctx()).map(|(width, height)| DesktopMode {
                width,
                height,
                refresh_hz: 60,
            });
            if !enabled || mode.is_some() {
                self.backend.send(Command::ConfigureHostDevices {
                    local_id: viewing.local_id,
                    request: tsremote_protocol::message::HostDevicesConfigure {
                        mute_speakers: None,
                        virtual_display: enabled.then_some(mode).flatten(),
                        disable_virtual_display: !enabled,
                    },
                });
            }
        }
        if let Some(reason) = &state.virtual_display_reason {
            ui.small(reason);
        }
        if let Some((width, height)) = local_pixels(ui.ctx()) {
            ui.small(format!("控制端屏幕：{width} × {height}"));
        }
        ui.small("虚拟屏关闭、远控结束或断开时回收。");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn follows_new_monitor_exact_pixels_and_preserves_nearest_refresh() {
        let modes = [
            DesktopMode {
                width: 3840,
                height: 2400,
                refresh_hz: 60,
            },
            DesktopMode {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
            },
            DesktopMode {
                width: 1920,
                height: 1080,
                refresh_hz: 144,
            },
        ];
        assert_eq!(matching_mode(&modes, (3840, 2400), 144), Some(modes[0]));
        assert_eq!(matching_mode(&modes, (1920, 1080), 120), Some(modes[2]));
        assert_eq!(matching_mode(&modes, (2880, 1800), 60), Some(modes[0]));
    }
}
