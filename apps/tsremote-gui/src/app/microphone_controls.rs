use super::*;
use tsremote_protocol::message::MicrophoneCommand;

impl App {
    pub(super) fn stop_microphone(&mut self, id: u64) {
        let owned = self.microphone_requested || self.microphone.is_some();
        self.microphone = None;
        self.microphone_requested = false;
        if owned {
            self.backend.send(Command::ConfigureMicrophone {
                local_id: id,
                command: MicrophoneCommand::Stop,
            });
        }
    }
    pub(super) fn pump_microphone(&mut self, ctx: &egui::Context, id: u64) {
        let state = self.backend.read(|m| {
            m.microphone_state
                .as_ref()
                .filter(|(local_id, _)| *local_id == id)
                .map(|(_, s)| s.clone())
        });
        if !self.microphone_requested {
            self.microphone = None;
            return;
        }
        if state.as_ref().is_some_and(|s| s.error.is_some()) {
            self.microphone = None;
            self.microphone_requested = false;
            return;
        }
        if state
            .as_ref()
            .and_then(|s| s.active_output.as_ref())
            .is_some()
        {
            if self.microphone.is_none() {
                match crate::microphone::MicrophoneStream::spawn() {
                    Ok(stream) => self.microphone = Some(stream),
                    Err(error) => {
                        self.stop_microphone(id);
                        self.backend
                            .notify(false, format!("无法开启本机麦克风：{error}"));
                        return;
                    }
                }
            }
            ctx.request_repaint_after(Duration::from_millis(16));
            let events = self
                .microphone
                .as_ref()
                .map(|m| m.drain())
                .unwrap_or_default();
            for event in events {
                match event {
                    crate::microphone::MicrophoneEvent::Frame(data) => self
                        .backend
                        .send(Command::MicrophoneFrame { local_id: id, data }),
                    crate::microphone::MicrophoneEvent::Error(error) => {
                        self.stop_microphone(id);
                        self.backend
                            .notify(false, format!("麦克风上传已停止：{error}"));
                        break;
                    }
                }
            }
        } else {
            self.microphone = None;
        }
    }
    pub(super) fn microphone_controls(&mut self, ui: &mut egui::Ui, id: u64) {
        ui.small("将本机麦克风传到被控端选定的音频输出。供远端软件录音时，请选已安装的虚拟音频线缆输入；本软件不安装驱动。");
        if ui.button("检测被控端音频输出").clicked() {
            self.backend.send(Command::ConfigureMicrophone {
                local_id: id,
                command: MicrophoneCommand::ListOutputs,
            });
        }
        let state = self.backend.read(|m| {
            m.microphone_state
                .as_ref()
                .filter(|(local_id, _)| *local_id == id)
                .map(|(_, s)| s.clone())
        });
        if let Some(state) = state {
            if let Some(error) = &state.error {
                ui.colored_label(Color32::from_rgb(172, 83, 35), error);
            }
            for output in &state.outputs {
                ui.radio_value(
                    &mut self.microphone_output,
                    Some(output.id.clone()),
                    &output.name,
                );
            }
            if state.outputs.is_empty() {
                ui.small("未发现可用输出。请先在被控端配置音频设备。");
            }
        }
        let mut enabled = self.microphone_requested;
        if ui
            .add_enabled(
                self.microphone_output.is_some(),
                egui::Checkbox::new(&mut enabled, "开启麦克风上传"),
            )
            .changed()
        {
            if enabled {
                self.sound = false;
                self.backend.send(Command::SetAudio {
                    local_id: id,
                    enabled: false,
                });
                self.microphone_requested = true;
                self.backend.send(Command::ConfigureMicrophone {
                    local_id: id,
                    command: MicrophoneCommand::Start {
                        output_device: self.microphone_output.clone().unwrap(),
                    },
                });
            } else {
                self.stop_microphone(id);
            }
        }
        if self.microphone.is_some() {
            ui.small("● 正在上传本机麦克风；已关闭被控端声音回传以避免回声。");
        }
    }
}
