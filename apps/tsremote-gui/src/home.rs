//! Device-first home screen. Actions are dispatched by the app's backend.

use eframe::egui::{self, Color32, RichText, Stroke};
use tsremote_ipc::control::{DeviceView, StatusInfo};

const SIDEBAR: Color32 = Color32::from_rgb(243, 246, 251);
const BLUE: Color32 = Color32::from_rgb(36, 105, 229);
const TEXT: Color32 = Color32::from_rgb(28, 39, 57);
const MUTED: Color32 = Color32::from_rgb(92, 108, 128);
const GREEN: Color32 = Color32::from_rgb(20, 132, 80);

#[derive(Default)]
pub(crate) struct State {
    selected: Option<String>,
    user_selected: bool,
    filter: String,
    manual_target: String,
    pub(crate) show_backend: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    #[default]
    Devices,
    Sessions,
    Paired,
    Log,
    Settings,
    Screen,
}

pub(crate) enum Action {
    Navigate(Page),
    Refresh {
        rediscover: bool,
    },
    Control {
        target: String,
        local_id: Option<u64>,
    },
    ControlInNewWindow {
        target: String,
    },
    Connect {
        target: String,
        code: Option<String>,
    },
    Disconnect(u64),
    SendFiles(u64),
    Ping(String),
    Remove(String),
    SetIncomingAllowed {
        device: String,
        allowed: bool,
    },
}

pub(crate) struct Model<'a> {
    pub(crate) devices: &'a [DeviceView],
    pub(crate) status: &'a StatusInfo,
    pub(crate) sessions: usize,
    pub(crate) paired: usize,
    pub(crate) viewing: Option<&'a str>,
    pub(crate) error: Option<&'a str>,
}

pub(crate) fn target(view: &DeviceView) -> String {
    if view.device.stable_id.is_empty() {
        view.device.name.clone()
    } else {
        view.device.stable_id.clone()
    }
}

fn online(view: &DeviceView) -> bool {
    view.device.is_self || (view.device.online && !view.device.key_expired)
}

fn status_text(view: &DeviceView) -> &'static str {
    if view.device.is_self {
        "本机"
    } else if view.device.key_expired {
        "密钥已过期"
    } else if view.device.online {
        "在线"
    } else {
        "离线"
    }
}

fn update_selection(state: &mut State, model: &Model<'_>) {
    let selection_missing = state
        .selected
        .as_deref()
        .is_none_or(|selected| !model.devices.iter().any(|view| target(view) == selected));
    // Discovery may initially return only this computer. Prefer a remote
    // device once it appears, unless the user deliberately selected this one.
    let remote_discovered = !state.user_selected
        && model.devices.iter().any(|view| !view.device.is_self)
        && state.selected.as_deref().is_some_and(|selected| {
            model
                .devices
                .iter()
                .any(|view| view.device.is_self && target(view) == selected)
        });
    if selection_missing || remote_discovered {
        state.user_selected = false;
        state.selected = model
            .devices
            .iter()
            .find(|view| !view.device.is_self && view.paired && online(view))
            .or_else(|| {
                model
                    .devices
                    .iter()
                    .find(|view| !view.device.is_self && online(view))
            })
            .or_else(|| model.devices.iter().find(|view| !view.device.is_self))
            .or_else(|| model.devices.first())
            .map(target);
    }
}

/// Draw the persistent left rail inside the caller's layout or frame.
/// Right-hand pages are rendered separately so navigation never replaces it.
pub(crate) fn show_sidebar(
    ui: &mut egui::Ui,
    state: &mut State,
    model: &Model<'_>,
    active: Page,
) -> Vec<Action> {
    update_selection(state, model);
    let mut actions = Vec::new();
    // Allocate the footer first: all navigation remains reachable even when
    // the discovered-device list needs to scroll.
    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
        sidebar_status(ui, state, model, true);
        sidebar_navigation(ui, model, &mut actions, active);
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            sidebar_devices(ui, state, model, &mut actions, active);
        });
    });
    actions
}

pub(crate) fn show_detail(ui: &mut egui::Ui, state: &mut State, model: &Model<'_>) -> Vec<Action> {
    update_selection(state, model);
    let mut actions = Vec::new();
    detail(ui, state, model, &mut actions);
    actions
}

fn sidebar_devices(
    ui: &mut egui::Ui,
    state: &mut State,
    model: &Model<'_>,
    actions: &mut Vec<Action>,
    active: Page,
) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 36.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 9.0, BLUE);
        monitor_icon(ui.painter(), rect.center(), 18.0, Color32::WHITE);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new("TS Remote").size(21.0).strong().color(TEXT));
            ui.label(RichText::new("私有网络 · 远程桌面").size(11.0).color(MUTED));
        });
    });
    ui.add_space(20.0);
    ui.horizontal(|ui| {
        ui.strong("我的设备");
        ui.label(RichText::new(model.devices.len().to_string()).color(MUTED));
        if ui.small_button("刷新").clicked() {
            actions.push(Action::Refresh { rediscover: false });
        }
    });
    ui.add(
        egui::TextEdit::singleline(&mut state.filter)
            .hint_text("搜索设备名称或地址")
            .desired_width(f32::INFINITY),
    );
    ui.add_space(6.0);
    let needle = state.filter.trim().to_lowercase();
    let list_height = ui.available_height().max(1.0);
    egui::ScrollArea::vertical()
        .id_salt("home-device-list")
        .min_scrolled_height(0.0)
        .max_height(list_height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut shown = 0;
            for view in model.devices {
                let address = view
                    .device
                    .preferred_address()
                    .map(|value| value.to_string())
                    .unwrap_or_default();
                if !needle.is_empty()
                    && !view.device.name.to_lowercase().contains(&needle)
                    && !view.device.dns_name.to_lowercase().contains(&needle)
                    && !address.contains(&needle)
                {
                    continue;
                }
                shown += 1;
                let id = target(view);
                let selected =
                    active == Page::Devices && state.selected.as_deref() == Some(id.as_str());
                if device_row(ui, view, selected).clicked() {
                    state.selected = Some(id);
                    state.user_selected = true;
                    actions.push(Action::Navigate(Page::Devices));
                }
            }
            if shown == 0 {
                ui.label(RichText::new("没有匹配的设备").color(MUTED));
            }
        });
}

fn monitor_icon(painter: &egui::Painter, center: egui::Pos2, width: f32, color: Color32) {
    let screen = egui::Rect::from_center_size(
        center - egui::vec2(0.0, 2.0),
        egui::vec2(width, width * 0.62),
    );
    let stroke = Stroke::new(1.6, color);
    painter.rect_stroke(screen, 2.0, stroke, egui::StrokeKind::Inside);
    painter.line_segment(
        [
            screen.center_bottom(),
            screen.center_bottom() + egui::vec2(0.0, 3.0),
        ],
        stroke,
    );
    painter.line_segment(
        [
            center + egui::vec2(-width * 0.23, width * 0.42),
            center + egui::vec2(width * 0.23, width * 0.42),
        ],
        stroke,
    );
}

fn device_row(ui: &mut egui::Ui, view: &DeviceView, selected: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 60.0), egui::Sense::click());
    let painter = ui.painter_at(rect);
    let fill = if selected {
        Color32::from_rgb(226, 235, 252)
    } else if response.hovered() {
        Color32::from_rgb(232, 238, 247)
    } else {
        SIDEBAR
    };
    painter.rect_filled(rect, 8.0, fill);
    if selected {
        painter.rect_filled(
            egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 15.0), egui::vec2(3.0, 30.0)),
            2.0,
            BLUE,
        );
    }
    // Fixed left anchors keep status dots and both text lines aligned.
    painter.circle_filled(
        rect.min + egui::vec2(16.0, 22.0),
        3.5,
        if online(view) {
            GREEN
        } else {
            Color32::from_rgb(153, 165, 182)
        },
    );
    let text_left = rect.left() + 30.0;
    let name: egui::WidgetText = RichText::new(&view.device.name)
        .size(14.0)
        .strong()
        .color(if selected { BLUE } else { TEXT })
        .into();
    let galley = name.into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        (rect.width() - 42.0).max(1.0),
        egui::TextStyle::Body,
    );
    painter.galley(egui::pos2(text_left, rect.top() + 10.0), galley, TEXT);
    let status = format!(
        "{}{}",
        status_text(view),
        if !view.device.is_self && view.paired {
            " · 已连接过"
        } else {
            ""
        }
    );
    painter.text(
        egui::pos2(text_left, rect.top() + 38.0),
        egui::Align2::LEFT_CENTER,
        status,
        egui::FontId::proportional(12.0),
        if selected {
            Color32::from_rgb(62, 100, 164)
        } else {
            MUTED
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::Button,
            ui.is_enabled(),
            selected,
            &view.device.name,
        )
    });
    response.on_hover_text(format!(
        "{}\n{}",
        view.device.name,
        view.device
            .preferred_address()
            .map(|address| address.to_string())
            .unwrap_or_default()
    ))
}

fn navigation_row(
    ui: &mut egui::Ui,
    label: &str,
    count: Option<usize>,
    selected: bool,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 35.0), egui::Sense::click());
    let painter = ui.painter_at(rect);
    if selected || response.hovered() {
        painter.rect_filled(
            rect,
            7.0,
            if selected {
                Color32::from_rgb(226, 235, 252)
            } else {
                Color32::from_rgb(233, 238, 246)
            },
        );
    }
    if selected {
        painter.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.left(), rect.top() + 10.0),
                egui::vec2(3.0, 15.0),
            ),
            2.0,
            BLUE,
        );
    }
    painter.text(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(14.0),
        if selected { BLUE } else { TEXT },
    );
    if let Some(count) = count {
        painter.text(
            egui::pos2(rect.right() - 14.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            count.to_string(),
            egui::FontId::proportional(12.5),
            MUTED,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, label)
    });
    response
}

fn sidebar_navigation(
    ui: &mut egui::Ui,
    model: &Model<'_>,
    actions: &mut Vec<Action>,
    active: Page,
) {
    if let Some(peer) = model.viewing
        && ui
            .add_sized(
                [ui.available_width(), 34.0],
                egui::Button::new("返回远程画面").truncate(),
            )
            .on_hover_text(peer)
            .clicked()
    {
        actions.push(Action::Navigate(Page::Screen));
    }
    // This rail is composed bottom-up; reverse the visual navigation order.
    for (label, count, page) in [
        ("运行日志", None, Page::Log),
        ("设置", None, Page::Settings),
        ("设备授权", Some(model.paired), Page::Paired),
        ("会话", Some(model.sessions), Page::Sessions),
    ] {
        if navigation_row(ui, label, count, active == page).clicked() {
            actions.push(Action::Navigate(page));
        }
    }
    ui.add_space(5.0);
    ui.separator();
    ui.add_space(5.0);
    if ui
        .add_sized(
            [ui.available_width(), 31.0],
            egui::Button::new("检测全部设备").frame(false),
        )
        .on_hover_text("恢复已移除的设备；被移除设备仍默认禁止控制本机，需要单独重新允许。")
        .clicked()
    {
        actions.push(Action::Refresh { rediscover: true });
    }
    ui.add_space(6.0);
}

fn sidebar_status(ui: &mut egui::Ui, state: &mut State, model: &Model<'_>, bottom_up: bool) {
    let backend = |ui: &mut egui::Ui, state: &mut State| {
        if ui.small_button("本机状态与后台管理").clicked() {
            state.show_backend = true;
        }
    };
    if bottom_up {
        backend(ui, state);
    } else {
        ui.add_space(8.0);
    }
    ui.label(
        RichText::new(format!(
            "窗口 v{} · 后台 v{}",
            tsremote_core::version::VERSION,
            model.status.app_version
        ))
        .size(11.5)
        .color(MUTED),
    );
    if bottom_up {
        ui.add_space(8.0);
    } else {
        backend(ui, state);
    }
}

fn detail(ui: &mut egui::Ui, state: &mut State, model: &Model<'_>, actions: &mut Vec<Action>) {
    egui::Frame::NONE.show(ui, |ui| {
        ui.set_min_width((ui.available_width() - 2.0).max(200.0));
        if let Some(error) = model.error { ui.colored_label(Color32::from_rgb(180, 45, 45), format!("暂时无法更新设备列表：{error}")); }
        let selected = state.selected.as_deref().and_then(|id| model.devices.iter().find(|view| target(view) == id));
        if let Some(view) = selected {
            let device = &view.device;
            let id = target(view);
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(50.0, 52.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 12.0, Color32::from_rgb(237, 243, 253));
                monitor_icon(ui.painter(), rect.center(), 28.0, BLUE);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.add(egui::Label::new(RichText::new(&device.name).size(23.0).strong()).truncate());
                    ui.label(RichText::new(format!("● {}", status_text(view))).size(12.0).color(if online(view) { GREEN } else { MUTED }));
                });
            });
            ui.add_space(6.0);
            ui.label(RichText::new(if device.is_self { "这是当前电脑，供 Tailscale 网络中已允许的设备连接。" } else { "通过 Tailscale 私有网络直接连接，无需配对码。" }).color(MUTED));
            ui.add_space(18.0);
            egui::Frame::NONE.fill(Color32::from_rgb(237, 244, 255)).corner_radius(10).inner_margin(24).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(4.0);
                    ui.label(RichText::new("远程桌面").size(25.0).strong().color(BLUE));
                    ui.add_space(8.0);
                    ui.label(RichText::new(if device.is_self { "本机已准备就绪" } else { "安全连接 · 键鼠控制 · 声音与剪贴板" }).color(MUTED));
                    ui.add_space(18.0);
                    let can_control = !device.is_self && online(view);
                    if ui.add_enabled(can_control, egui::Button::new(RichText::new(if device.is_self { "当前电脑" } else { "进入桌面  →" }).size(16.0).strong().color(Color32::WHITE)).fill(BLUE).min_size(egui::vec2(220.0, 44.0))).clicked() {
                        if model.viewing.is_some() { actions.push(Action::ControlInNewWindow { target: id.clone() }); }
                        else { actions.push(Action::Control { target: id.clone(), local_id: view.session_local_id }); }
                    }
                    ui.add_space(4.0);
                    if !device.is_self && !online(view) { ui.label(RichText::new("请检查被控端的 Tailscale、网络连接和密钥有效期。").color(MUTED)); }
                });
            });
            ui.add_space(12.0);
            if !device.is_self {
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(online(view), egui::Button::new("新窗口控制")).on_hover_text("在远控窗口中打开设备。").clicked() { actions.push(Action::ControlInNewWindow { target: id.clone() }); }
                    if ui.add_enabled(online(view), egui::Button::new("建立连接")).clicked() { actions.push(Action::Connect { target: id.clone(), code: None }); }
                    if ui.add_enabled(online(view), egui::Button::new("测试连接")).clicked() { actions.push(Action::Ping(id.clone())); }
                    if let Some(local_id) = view.session_local_id {
                        if ui.button("文件传输").on_hover_text("选择文件并发送；对端开启的会话请在会话页操作。").clicked() { actions.push(Action::SendFiles(local_id)); }
                        if ui.button("断开连接").clicked() { actions.push(Action::Disconnect(local_id)); }
                    }
                    if ui.button("禁止并移除").on_hover_text("先撤销该设备控制本机的权限，后台确认成功后再从列表移除。").clicked() { actions.push(Action::Remove(id.clone())); }
                });
                let mut allowed = view.incoming_allowed;
                if ui.checkbox(&mut allowed, "允许这台设备查看和控制本机").changed() {
                    actions.push(Action::SetIncomingAllowed { device: id.clone(), allowed });
                }
                ui.small("这是本机接受控制的权限；要控制对方，请在对方设备上允许本机。");
            }
            ui.add_space(18.0);
            ui.label(RichText::new("设备信息").strong().color(TEXT));
            ui.add_space(2.0);
            egui::Grid::new("home-device-info").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                for (label, value) in [
                    ("设备地址", device.preferred_address().map(|value| value.to_string()).unwrap_or_else(|| "暂无地址".to_owned())),
                    ("操作系统", device.os.clone()),
                    ("网络路径", if device.is_self { "本机".to_owned() } else { device.path.to_string() }),
                    ("连接状态", view.session_state.clone().unwrap_or_else(|| "尚未连接".to_owned())),
                ] { ui.label(RichText::new(label).color(MUTED)); ui.label(value); ui.end_row(); }
            });
        } else {
            ui.heading("从这里连接你的设备");
            ui.add_space(12.0);
            ui.label("请先在两台电脑上登录 Tailscale，再点击左侧“检测全部设备”。也可在下方输入设备名称或地址。");
        }
        ui.add_space(18.0); ui.separator(); ui.add_space(10.0);
        ui.strong("设备授权");
        ui.label("Tailscale 网络中的设备默认可连接，在设备详情或授权页可分别关闭。移除的设备默认禁止控制本机。");
        ui.add_space(12.0);
        egui::CollapsingHeader::new("手动连接设备").id_salt("home-manual-connect").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::TextEdit::singleline(&mut state.manual_target).hint_text("设备名称或地址").desired_width(190.0));
                if ui.add_enabled(!state.manual_target.trim().is_empty(), egui::Button::new("连接")).clicked() {
                    actions.push(Action::Connect { target: state.manual_target.trim().to_owned(), code: None });
                }
            });
        });
    });
}
