//! Native monitor windows share one decoded desktop and retain separate input focus.
use super::*;
use tsremote_protocol::input::InputEvent;
use tsremote_protocol::message::{HostDisplayAction, HostDisplayTarget};

pub(super) struct DisplayWindow {
    display: u8,
    position: Option<egui::Pos2>,
    focus: bool,
    app: Box<App>,
}

fn viewport_id(local_id: u64, display: u8) -> egui::ViewportId {
    egui::ViewportId::from_hash_of(("tsremote-monitor", local_id, display))
}

fn monitor_uv(targets: &[HostDisplayTarget], display: u8) -> Option<egui::Rect> {
    let active: Vec<_> = targets
        .iter()
        .filter(|t| t.active && t.width > 0 && t.height > 0)
        .collect();
    let selected = active.iter().find(|t| t.index == Some(display))?;
    let left = active.iter().map(|t| i64::from(t.left)).min()?;
    let top = active.iter().map(|t| i64::from(t.top)).min()?;
    let right = active
        .iter()
        .map(|t| i64::from(t.left) + i64::from(t.width))
        .max()?;
    let bottom = active
        .iter()
        .map(|t| i64::from(t.top) + i64::from(t.height))
        .max()?;
    let width = (right - left) as f32;
    let height = (bottom - top) as f32;
    Some(egui::Rect::from_min_size(
        egui::pos2(
            (i64::from(selected.left) - left) as f32 / width,
            (i64::from(selected.top) - top) as f32 / height,
        ),
        egui::vec2(
            selected.width as f32 / width,
            selected.height as f32 / height,
        ),
    ))
}

pub(super) fn map_pointer_to_desktop(
    mut events: Vec<InputEvent>,
    uv: egui::Rect,
) -> Vec<InputEvent> {
    for event in &mut events {
        if let InputEvent::MouseMove { x, y } = event {
            *x = ((uv.left() + f32::from(*x) / 65535.0 * uv.width()) * 65535.0)
                .round()
                .clamp(0.0, 65535.0) as u16;
            *y = ((uv.top() + f32::from(*y) / 65535.0 * uv.height()) * 65535.0)
                .round()
                .clamp(0.0, 65535.0) as u16;
        }
    }
    events
}

impl App {
    pub(super) fn display_uv(&self, local_id: u64, display: u8) -> Option<egui::Rect> {
        self.backend.read(|m| {
            m.host_display_state
                .as_ref()
                .filter(|(id, _)| *id == local_id)
                .and_then(|(_, state)| monitor_uv(&state.targets, display))
        })
    }

    pub(super) fn host_display_command(&self, local_id: u64, action: HostDisplayAction) {
        self.backend.send(Command::ConfigureHostDisplay {
            local_id,
            request: tsremote_protocol::message::HostDisplayConfigure { action },
        });
    }

    pub(super) fn select_remote_display(&mut self, viewing: &Viewing, display: u8) {
        self.release_remote_input(viewing.local_id);
        self.follow_attempt = None;
        self.follow_candidate = None;
        let composite = self.backend.read(|m| {
            m.viewing
                .as_ref()
                .is_some_and(|v| v.wanted_display == VideoRequest::ALL_DISPLAYS)
        });
        if composite {
            self.selected_display = Some(display);
            self.backend.send(Command::ConfigureDesktop {
                local_id: viewing.local_id,
                display,
                mode: None,
                restore_mode: false,
                prevent_sleep: true,
            });
        } else {
            self.backend.send(Command::SelectDisplay {
                local_id: viewing.local_id,
                display,
            });
        }
    }

    pub(super) fn display_strip(&mut self, ui: &mut egui::Ui, viewing: &Viewing) {
        let targets = self
            .backend
            .read(|m| {
                m.host_display_state
                    .as_ref()
                    .filter(|(id, _)| *id == viewing.local_id)
                    .map(|(_, s)| s.targets.clone())
            })
            .unwrap_or_default();
        let frame = egui::Frame::new()
            .fill(Color32::from_rgb(237, 242, 249))
            .inner_margin(5);
        frame.show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("monitor-strip")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (index, display) in viewing.displays.iter().enumerate() {
                            let index = index as u8;
                            let target = targets.iter().find(|t| t.index == Some(index));
                            let label = format!(
                                "{}屏 {} · {}×{}",
                                if target.is_some_and(|t| t.is_virtual) {
                                    "虚拟"
                                } else {
                                    "显示"
                                },
                                index + 1,
                                display.width,
                                display.height
                            );
                            let response = ui.add(
                                egui::Button::selectable(viewing.wanted_display == index, label)
                                    .sense(egui::Sense::click_and_drag()),
                            );
                            if response.clicked() {
                                self.select_remote_display(viewing, index);
                            }
                            if response.drag_stopped() && !self.borrowed_view {
                                let origin = ui.input(|i| {
                                    i.viewport().outer_rect.map(|r| r.min).unwrap_or_default()
                                });
                                let position = ui
                                    .input(|i| i.pointer.latest_pos())
                                    .map(|p| origin + p.to_vec2());
                                self.display_detach_request = Some((index, position));
                            }
                            response.context_menu(|ui| {
                                if ui.button("选中此屏幕").clicked() {
                                    self.select_remote_display(viewing, index);
                                    ui.close();
                                }
                                if !self.borrowed_view && ui.button("分离为独立窗口").clicked()
                                {
                                    self.display_detach_request = Some((index, None));
                                    ui.close();
                                }
                                if ui.button("仅使用虚拟屏").clicked() {
                                    self.host_display_command(
                                        viewing.local_id,
                                        HostDisplayAction::OnlyVirtual { enabled: true },
                                    );
                                    ui.close();
                                }
                                if ui.button("恢复所有显示屏").clicked() {
                                    self.host_display_command(
                                        viewing.local_id,
                                        HostDisplayAction::OnlyVirtual { enabled: false },
                                    );
                                    ui.close();
                                }
                                if ui.button("分辨率与刷新率…").clicked() {
                                    self.select_remote_display(viewing, index);
                                    self.control_center_open = true;
                                    self.screen_menu = ScreenMenu::Display;
                                    ui.close();
                                }
                                ui.menu_button("观看缩放", |ui| self.scale_controls(ui));
                                if let Some(target) = target {
                                    ui.menu_button("被控端系统缩放", |ui| {
                                        for percent in [100, 125, 150, 175, 200, 225, 250, 300] {
                                            if ui
                                                .selectable_label(
                                                    target.scale_percent == Some(percent),
                                                    format!("{percent}%"),
                                                )
                                                .clicked()
                                            {
                                                self.host_display_command(
                                                    viewing.local_id,
                                                    HostDisplayAction::Scale {
                                                        device: target.device.clone(),
                                                        percent,
                                                    },
                                                );
                                                ui.close();
                                            }
                                        }
                                    });
                                    if target.is_virtual && ui.button("删除此虚拟屏").clicked()
                                    {
                                        self.host_display_command(
                                            viewing.local_id,
                                            HostDisplayAction::RemoveVirtual {
                                                device: target.device.clone(),
                                            },
                                        );
                                        ui.close();
                                    }
                                }
                            });
                        }
                        if ui.button("＋ 虚拟屏").clicked() {
                            self.host_display_command(
                                viewing.local_id,
                                HostDisplayAction::AddVirtual,
                            );
                        }
                        ui.small("拖动屏幕标签可分离窗口 · 右键设置");
                    });
                });
        });
    }

    pub(super) fn show_display_windows(&mut self, ctx: &egui::Context) {
        if let Some((display, position)) = self.display_detach_request.take() {
            self.detach_monitor(ctx, display, position);
        }
        let Some(viewing) = self.backend.read(|m| m.viewing.clone()) else {
            self.display_windows.clear();
            return;
        };
        if self.backend.read(|m| {
            m.host_display_state
                .as_ref()
                .is_some_and(|(id, state)| *id == viewing.local_id && state.only_virtual)
        }) {
            self.display_windows.clear();
            return;
        }
        let mut windows = std::mem::take(&mut self.display_windows);
        windows.retain_mut(|window| {
            let mut close = false;
            let mut builder = egui::ViewportBuilder::default()
                .with_title(format!(
                    "TS Remote · {} · 显示屏 {}",
                    viewing.peer,
                    window.display + 1
                ))
                .with_inner_size([1120.0, 760.0])
                .with_min_inner_size([640.0, 420.0])
                .with_taskbar(true);
            if let Some(position) = window.position.take() {
                builder = builder.with_position(position);
            }
            ctx.show_viewport_immediate(
                viewport_id(viewing.local_id, window.display),
                builder,
                |ui, _| {
                    if ui.input(|i| i.viewport().close_requested()) {
                        close = true;
                        return;
                    }
                    if window.focus {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                        window.focus = false;
                    }
                    window.app.render_ui(ui);
                    close |= window.app.remote_closed;
                },
            );
            !close
        });
        self.display_windows = windows;
    }

    fn detach_monitor(&mut self, _ctx: &egui::Context, display: u8, position: Option<egui::Pos2>) {
        if let Some(window) = self
            .display_windows
            .iter_mut()
            .find(|w| w.display == display)
        {
            window.focus = true;
            return;
        }
        let Some(viewing) = self.backend.read(|m| m.viewing.clone()) else {
            return;
        };
        if self.display_uv(viewing.local_id, display).is_none() {
            self.host_display_command(viewing.local_id, HostDisplayAction::Refresh);
            self.backend.notify(
                false,
                "等待被控端更新显示屏信息；两端需要 0.2.10 或更新版本。",
            );
            return;
        }
        self.release_remote_input(viewing.local_id);
        self.shared_texture.get_or_insert_with(|| {
            std::sync::Arc::new(std::sync::Mutex::new(self.texture.clone()))
        });
        self.selected_display
            .get_or_insert(viewing.wanted_display.min(254));
        let mut app = App::new(
            self.backend.clone(),
            None,
            self.instance.clone(),
            self.preferences.clone(),
        );
        app.borrowed_view = true;
        app.remote_child = true;
        app.viewed = Some(viewing.local_id);
        app.tab = Tab::Screen;
        app.selected_display = Some(display);
        app.shared_texture = self.shared_texture.clone();
        app.texture = self.texture.clone();
        app.sound = false;
        app.control = self.control;
        self.display_windows.push(DisplayWindow {
            display,
            position,
            focus: true,
            app: Box::new(app),
        });
        if viewing.wanted_display != VideoRequest::ALL_DISPLAYS {
            self.texture = None;
            if let Some(shared) = &self.shared_texture {
                *shared.lock().unwrap_or_else(|p| p.into_inner()) = None;
            }
            self.backend.send(Command::SelectDisplay {
                local_id: viewing.local_id,
                display: VideoRequest::ALL_DISPLAYS,
            });
        }
        self.backend.send(Command::ConfigureDesktop {
            local_id: viewing.local_id,
            display,
            mode: None,
            restore_mode: false,
            prevent_sleep: true,
        });
    }

    pub(super) fn maintain_display_windows(&mut self, ctx: &egui::Context) {
        let Some(local_id) = self.viewed else {
            return;
        };
        for window in &mut self.display_windows {
            if let Some(info) = ctx.input(|i| {
                i.raw
                    .viewports
                    .get(&viewport_id(local_id, window.display))
                    .cloned()
            }) {
                window.app.maintain_viewport_activity(&info);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn target(index: u8, left: i32, top: i32, width: u32, height: u32) -> HostDisplayTarget {
        HostDisplayTarget {
            device: format!("DISPLAY{index}"),
            name: String::new(),
            active: true,
            is_virtual: false,
            scale_percent: Some(100),
            index: Some(index),
            left,
            top,
            width,
            height,
        }
    }
    #[test]
    fn negative_monitor_positions_crop_and_route_the_same_desktop() {
        let targets = vec![
            target(0, 0, 0, 1920, 1080),
            target(1, -1280, -200, 1280, 1024),
        ];
        let uv = monitor_uv(&targets, 1).unwrap();
        assert_eq!(uv.min, egui::Pos2::ZERO);
        assert!((uv.width() - 0.4).abs() < 0.0001);
        assert!((uv.height() - 0.8).abs() < 0.0001);
        let mapped = map_pointer_to_desktop(
            vec![
                InputEvent::MouseMove { x: 65535, y: 65535 },
                InputEvent::Key {
                    vk: 0x41,
                    down: true,
                },
            ],
            uv,
        );
        assert_eq!(mapped[0], InputEvent::MouseMove { x: 26214, y: 52428 });
        assert_eq!(
            mapped[1],
            InputEvent::Key {
                vk: 0x41,
                down: true
            }
        );
        assert!(monitor_uv(&targets, 2).is_none());
    }
    #[test]
    fn closing_a_detached_monitor_does_not_stop_its_shared_remote_session() {
        let (backend, mut receive) = Backend::for_ui_test(Default::default());
        let mut app = App::new(backend, None, None, Preferences::default());
        app.borrowed_view = true;
        app.viewed = Some(7);
        app.remote_child = true;
        app.exit_remote(&egui::Context::default(), 7);
        drop(app);
        while let Some(command) = receive() {
            assert!(!matches!(command, Command::StopVideo { .. }));
        }
    }

    #[test]
    fn remote_screen_render_processes_monitor_detach_requests() {
        let viewing = Viewing {
            local_id: 7,
            peer: "peer".into(),
            quality: Quality {
                max_width: 0,
                fps: 30,
                bitrate_kbps: 8000,
            },
            wanted_display: 0,
            displays: vec![],
            display: 0,
            cursor: 0,
            restored_audio: None,
        };
        let mut model = crate::backend::Model::default();
        model.viewing = Some(viewing);
        let (backend, mut receive) = Backend::for_ui_test(model);
        let mut app = App::new(backend, None, None, Preferences::default());
        app.viewed = Some(7);
        app.tab = Tab::Screen;
        app.display_detach_request = Some((0, None));
        let mut output = egui::Context::default().run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                ..Default::default()
            },
            |ui| app.render_ui(ui),
        );
        output.textures_delta.clear();
        assert!(
            app.display_detach_request.is_none(),
            "the remote-screen branch must handle detach requests"
        );
        let mut refresh = false;
        while let Some(command) = receive() {
            refresh |= matches!(
                command,
                Command::ConfigureHostDisplay {
                    local_id: 7,
                    request: tsremote_protocol::message::HostDisplayConfigure {
                        action: HostDisplayAction::Refresh
                    }
                }
            );
        }
        assert!(
            refresh,
            "detaching without geometry requests a current monitor report"
        );
    }
}
