//! Slow local service and diagnostics actions run away from the paint thread.
use super::*;

impl App {
    pub(super) fn local_virtual_display_controls(&mut self, ui: &mut egui::Ui) {
        ui.strong("本机虚拟显示屏");
        ui.small("将虚拟屏安装到当前电脑，供其他设备远控本机时选择。内置离线驱动包，需要 Windows 管理员授权。");
        if ui
            .add_enabled(
                self.local_work.is_none(),
                egui::Button::new("在本机安装 / 修复虚拟屏…"),
            )
            .clicked()
        {
            self.local_action(ui.ctx(), crate::local::install_virtual_display_driver);
        }
        if self.local_work.is_some() {
            ui.spinner();
        }
        if let Some(result) = &self.local_work_result {
            ui.label(result);
        }
        let names = tsremote_platform::virtual_display::active_display_names();
        if names.is_empty() {
            ui.small("本机尚未检测到活动虚拟屏。");
        } else {
            ui.small(format!("已检测到：{}", names.join("、")));
        }
        ui.small("驱动作为 Windows 设备保留；断开远控只恢复临时分辨率，不删除虚拟显示设备。");
    }
    pub(crate) fn close_to_tray(&self) -> bool {
        self.preferences.close_to_tray
    }
    /// Whether quitting must stop the installed background first.
    pub(crate) fn stop_background_on_exit(&self) -> bool {
        self.preferences.stop_background_on_exit
    }
    pub(crate) fn set_tray_available(&mut self, available: bool) {
        self.tray_available = available;
    }
    pub(super) fn local_action(
        &mut self,
        ctx: &egui::Context,
        task: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) {
        if self.local_work.is_some() {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        match std::thread::Builder::new()
            .name("tsremote-local-settings".into())
            .spawn(move || {
                let _ = sender.send(task());
                ctx.request_repaint();
            }) {
            Ok(_) => {
                self.local_work = Some(receiver);
                self.local_work_result = Some("正在处理，请完成 Windows 授权…".into());
            }
            Err(error) => self.local_work_result = Some(format!("无法启动操作：{error}")),
        }
    }
    pub(super) fn poll_local_work(&mut self) {
        if let Some(receiver) = &self.local_work {
            match receiver.try_recv() {
                Ok(result) => {
                    let ok = result.is_ok();
                    let text = result.unwrap_or_else(|e| e);
                    self.backend.notify(ok, text.clone());
                    self.local_work_result = Some(text);
                    self.local_work = None;
                    self.backend.send(Command::Refresh);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.local_work = None;
                    self.local_work_result = Some("操作线程已退出，请重试。".into());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }
    pub(super) fn data_settings(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| self.local_virtual_display_controls(ui));
        ui.add_space(8.0);
        ui.group(|ui| {
            ui.strong("启动与后台运行");
            if self.instance.is_none() {
                match tsremote_platform::autostart::get() {
                    Ok(mut enabled) => {
                        if ui
                            .add_enabled(
                                self.local_work.is_none(),
                                egui::Checkbox::new(&mut enabled, "登录 Windows 后自动启动到后台"),
                            )
                            .changed()
                        {
                            self.local_action(ui.ctx(), move || {
                                tsremote_platform::autostart::set(enabled)
                                    .map_err(|e| e.to_string())?;
                                Ok(if enabled {
                                    "已开启登录自启动，启动后显示托盘图标。请保留当前程序所在目录。"
                                } else {
                                    "已关闭登录自启动。"
                                }
                                .to_owned())
                            });
                        }
                    }
                    Err(error) => {
                        ui.label(format!("无法读取启动设置：{error}"));
                    }
                }
            }
            if ui
                .checkbox(
                    &mut self.preferences.close_to_tray,
                    "关闭主窗口时收起到托盘",
                )
                .changed()
            {
                self.save_preferences();
            }
            if ui
                .checkbox(
                    &mut self.preferences.stop_background_on_exit,
                    "退出程序时停止接收被控连接",
                )
                .on_hover_text(
                    "开启时退出程序会立即断开并拒绝新的远控连接（后台保留、无需管理员授权），重新打开程序即恢复；关闭后退出仍可被远控。",
                )
                .changed()
            {
                self.save_preferences();
            }
            if ui
                .add_enabled(self.tray_available, egui::Button::new("收起到后台"))
                .clicked()
            {
                self.suspend_hidden_activity();
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            ui.small(
                "点击托盘图标可恢复窗口，托盘菜单可退出程序。已安装的后台服务随 Windows 启动。",
            );
        });
        ui.add_space(8.0);
        ui.group(|ui| {
            ui.strong("设备身份与数据来源");
            let status=self.backend.read(|m|m.status.clone());
            if let Some(status)=status {
                ui.label(format!("当前后台：{} · v{}",status.mode,status.app_version));
                ui.label(format!("当前资料目录：{}",status.data_dir));
            }
            if self.instance.is_none(){
                let selected=crate::startup::selected_data_source().ok().flatten();
                if crate::startup::historical_user_data_exists(){
                    ui.colored_label(Color32::from_rgb(153,101,22),"发现当前 Windows 用户的历史资料。切换后台即可恢复该资料库中的身份和配对。");
                }
                ui.small("用户后台与 Windows 服务各有独立身份。切换将中断当前连接，两套资料均保留；新版本记住本次选择。");
                ui.add_enabled_ui(self.local_work.is_none(),|ui|{
                    if ui.selectable_label(selected==Some(crate::startup::DataSource::User),"恢复 / 使用旧用户后台").clicked(){
                        self.local_action(ui.ctx(),||crate::startup::select_data_source(crate::startup::DataSource::User));
                    }
                    if ui.selectable_label(selected==Some(crate::startup::DataSource::Machine),"使用 Windows 服务资料").clicked(){
                        self.local_action(ui.ctx(),||crate::startup::select_data_source(crate::startup::DataSource::Machine));
                    }
                });
            }
            ui.small("资料存储在固定系统目录，升级或删除解压目录不会清除默认配对记录。显式指定的自定义资料目录需自行保留。");
        });
        ui.add_space(8.0);
        ui.group(|ui| {
            ui.strong("故障诊断");
            ui.small("检查后台与代理版本、数据目录、Tailscale、显示和权限，并导出脱敏报告。");
            if ui
                .add_enabled(self.local_work.is_none(), egui::Button::new("导出诊断报告"))
                .clicked()
            {
                let instance = self.instance.clone();
                self.local_action(ui.ctx(), move || {
                    crate::local::export_diagnostics(instance.as_deref())
                        .map(|path| format!("诊断报告已保存：{}", path.display()))
                });
            }
            if let Some(result) = &self.local_work_result {
                ui.label(result);
            }
        });
    }
}
