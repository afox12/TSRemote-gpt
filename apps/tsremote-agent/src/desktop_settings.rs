//! Temporary host settings owned by the capture thread, separate from encoding.

use std::path::PathBuf;

use tokio::sync::mpsc::UnboundedSender;
use tsremote_ipc::agent::AgentMessage;
use tsremote_platform::display_mode::{self, DisplayMode, DisplayModeLease};
use tsremote_platform::power::SleepGuard;
use tsremote_protocol::message::{
    DesktopConfigure, DesktopMode, DesktopState, HostDevicesConfigure, HostDevicesState,
    SecurityConfigure, SecurityState,
};

const VIRTUAL_DISPLAY_UNAVAILABLE: &str = "当前主机尚未安装 TS Remote 虚拟显示驱动。可在安装包中以管理员运行 installer\\scripts\\install-virtual-display.ps1；安装并重新连接后，现有虚拟显示器可从屏幕列表选择。不会修改或删除其他软件的显示设备。";

fn wire(mode: DisplayMode) -> DesktopMode {
    DesktopMode {
        width: mode.width,
        height: mode.height,
        refresh_hz: mode.refresh_hz,
    }
}

pub(crate) struct DesktopSettings {
    lease: Result<DisplayModeLease, String>,
    sleep: Option<SleepGuard>,
    prevent_sleep: bool,
    lock_on_end: bool,
    speaker_mute: Option<tsremote_audio::SpeakerMuteLease>,
}

impl DesktopSettings {
    pub(crate) fn new(journal_dir: PathBuf) -> Self {
        let lease = DisplayModeLease::new(journal_dir).map_err(|error| error.to_string());
        if let Err(reason) = &lease {
            tracing::warn!(%reason, "cannot recover temporary display mode");
        }
        Self {
            lease,
            sleep: None,
            prevent_sleep: false,
            lock_on_end: false,
            speaker_mute: None,
        }
    }

    fn failure(notices: &UnboundedSender<AgentMessage>, reason: impl ToString) {
        let reason = reason.to_string();
        tracing::warn!(%reason, "temporary desktop settings failed");
        let _ = notices.send(AgentMessage::DesktopSettingsFailed { reason });
    }

    fn power(&mut self, enabled: bool) -> Result<(), String> {
        if self.sleep.is_none() && enabled {
            self.sleep = Some(SleepGuard::new().map_err(|error| error.to_string())?);
        }
        if let Some(sleep) = &self.sleep {
            sleep
                .set_prevent_sleep(enabled)
                .map_err(|error| error.to_string())?;
        }
        self.prevent_sleep = enabled;
        Ok(())
    }

    pub(crate) fn begin(&mut self, display: u32, notices: &UnboundedSender<AgentMessage>) {
        self.lock_on_end = false;
        if let Err(reason) = self.power(true) {
            Self::failure(notices, reason);
        }
        self.report(display, notices);
        self.report_security(notices);
        self.report_host_devices(notices);
    }

    pub(crate) fn restore(&mut self, notices: &UnboundedSender<AgentMessage>) {
        if let Ok(lease) = &mut self.lease
            && let Err(reason) = lease.restore()
        {
            Self::failure(notices, reason);
        }
    }

    pub(crate) fn finish(&mut self, notices: &UnboundedSender<AgentMessage>) {
        self.finish_with_lock(notices, tsremote_platform::desktop::lock_workstation);
    }

    fn finish_with_lock(
        &mut self,
        notices: &UnboundedSender<AgentMessage>,
        lock: impl FnOnce() -> tsremote_platform::Result<()>,
    ) {
        self.restore(notices);
        if let Err(reason) = self.restore_speakers() {
            Self::failure(
                notices,
                format!("远控已结束，但无法恢复被控端音响：{reason}"),
            );
        }
        if let Err(reason) = self.power(false) {
            Self::failure(notices, reason);
        }
        self.sleep = None;
        self.prevent_sleep = false;
        // Consume the per-view policy before calling Windows, including errors:
        // an old controller must never arm a future, unrelated remote view.
        if std::mem::take(&mut self.lock_on_end)
            && let Err(reason) = lock()
        {
            Self::failure(notices, format!("远控已结束，但无法锁定被控端：{reason}"));
        }
    }

    pub(crate) fn configure_security(
        &mut self,
        request: SecurityConfigure,
        notices: &UnboundedSender<AgentMessage>,
    ) {
        self.lock_on_end = request.lock_on_end;
        self.report_security(notices);
    }

    fn report_security(&self, notices: &UnboundedSender<AgentMessage>) {
        let _ = notices.send(AgentMessage::SecurityState {
            state: SecurityState {
                lock_on_end: self.lock_on_end,
            },
        });
    }

    fn restore_speakers(&mut self) -> Result<(), String> {
        if let Some(lease) = self.speaker_mute.as_mut() {
            lease.restore().map_err(|error| error.to_string())?;
        }
        self.speaker_mute = None;
        Ok(())
    }

    pub(crate) fn configure_host_devices(
        &mut self,
        request: HostDevicesConfigure,
        notices: &UnboundedSender<AgentMessage>,
    ) {
        let result = match request.mute_speakers {
            Some(true) if self.speaker_mute.is_none() => {
                tsremote_audio::SpeakerMuteLease::acquire()
                    .map(|lease| self.speaker_mute = Some(lease))
                    .map_err(|error| error.to_string())
            }
            Some(false) => self.restore_speakers(),
            _ => Ok(()),
        };
        if let Err(reason) = result {
            Self::failure(notices, reason);
        }
        if request.virtual_display.is_some() {
            Self::failure(notices, VIRTUAL_DISPLAY_UNAVAILABLE);
        }
        self.report_host_devices(notices);
    }

    fn report_host_devices(&self, notices: &UnboundedSender<AgentMessage>) {
        let _ = notices.send(AgentMessage::HostDevicesState {
            state: HostDevicesState {
                speakers_muted: tsremote_audio::speakers_muted().unwrap_or(false),
                mute_active: self
                    .speaker_mute
                    .as_ref()
                    .is_some_and(tsremote_audio::SpeakerMuteLease::is_active),
                virtual_display: None,
                virtual_display_available: false,
                virtual_display_reason: Some(VIRTUAL_DISPLAY_UNAVAILABLE.into()),
            },
        });
    }

    fn device(display: u32) -> Result<String, String> {
        tsremote_capture::displays()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|monitor| monitor.index == display)
            .map(|monitor| monitor.name)
            .ok_or_else(|| "所选显示器已断开，未修改显示设置。".into())
    }

    pub(crate) fn configure(
        &mut self,
        request: DesktopConfigure,
        shared: u32,
        notices: &UnboundedSender<AgentMessage>,
    ) {
        let result = (|| -> Result<(), String> {
            if u32::from(request.display) != shared {
                return Err("只能修改当前正在远控的显示器。".into());
            }
            if request.mode.is_some() || request.restore_mode {
                if request.mode.is_some() && request.restore_mode {
                    return Err("不能同时切换并恢复显示模式。".into());
                }
                if !tsremote_platform::desktop::input_is_default().unwrap_or(false) {
                    return Err("请关闭被控端的系统授权或锁屏页面后再修改显示设置。".into());
                }
                let device = Self::device(shared)?;
                let lease = self.lease.as_mut().map_err(|error| error.clone())?;
                match request.mode {
                    Some(mode) if mode.is_valid() => {
                        lease
                            .apply(
                                &device,
                                DisplayMode {
                                    width: mode.width,
                                    height: mode.height,
                                    refresh_hz: mode.refresh_hz,
                                },
                            )
                            .map_err(|error| error.to_string())?;
                    }
                    Some(_) => return Err("请求的显示模式无效。".into()),
                    None => lease.restore().map_err(|error| error.to_string())?,
                }
            }
            self.power(request.prevent_sleep)
        })();
        if let Err(reason) = result {
            Self::failure(notices, reason);
        }
        self.report(shared, notices);
    }

    pub(crate) fn report(&self, display: u32, notices: &UnboundedSender<AgentMessage>) {
        let result = (|| -> Result<DesktopState, String> {
            let device = Self::device(display)?;
            let current =
                wire(display_mode::current_mode(&device).map_err(|error| error.to_string())?);
            let mut supported: Vec<_> = display_mode::modes(&device)
                .map_err(|error| error.to_string())?
                .into_iter()
                .map(wire)
                .filter(|mode| mode.is_valid())
                .take(tsremote_protocol::limits::MAX_DESKTOP_MODES)
                .collect();
            if current.is_valid() && !supported.contains(&current) {
                supported.truncate(tsremote_protocol::limits::MAX_DESKTOP_MODES - 1);
                supported.push(current);
                supported.sort_unstable();
            }
            Ok(DesktopState {
                display: display.min(255) as u8,
                current,
                supported,
                changed: self.lease.as_ref().is_ok_and(DisplayModeLease::is_changed),
                prevent_sleep: self.prevent_sleep,
            })
        })();
        match result {
            Ok(state) => {
                let _ = notices.send(AgentMessage::DesktopState { state });
            }
            Err(reason) => Self::failure(notices, reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn isolated_settings() -> DesktopSettings {
        DesktopSettings {
            lease: Err("no display lease in policy-only tests".into()),
            sleep: None,
            prevent_sleep: false,
            lock_on_end: false,
            speaker_mute: None,
        }
    }

    #[test]
    fn lock_policy_is_reported_applied_once_and_reset_after_the_view() {
        let mut settings = isolated_settings();
        let (notices, mut received) = tokio::sync::mpsc::unbounded_channel();
        settings.configure_security(SecurityConfigure { lock_on_end: true }, &notices);
        assert_eq!(
            received.try_recv().unwrap(),
            AgentMessage::SecurityState {
                state: SecurityState { lock_on_end: true }
            }
        );
        let mut locked = false;
        settings.finish_with_lock(&notices, || {
            locked = true;
            Ok(())
        });
        assert!(locked);
        assert!(!settings.lock_on_end);
        settings.finish_with_lock(&notices, || panic!("an ended view must not lock twice"));
    }

    #[test]
    fn disabling_the_policy_cancels_a_pending_lock() {
        let mut settings = isolated_settings();
        let (notices, _) = tokio::sync::mpsc::unbounded_channel();
        settings.configure_security(SecurityConfigure { lock_on_end: true }, &notices);
        settings.configure_security(SecurityConfigure { lock_on_end: false }, &notices);
        settings.finish_with_lock(&notices, || panic!("the disabled policy must not lock"));
    }

    #[test]
    fn a_failed_lock_is_reported_without_leaking_the_policy_to_another_view() {
        let mut settings = isolated_settings();
        let (notices, mut received) = tokio::sync::mpsc::unbounded_channel();
        settings.configure_security(SecurityConfigure { lock_on_end: true }, &notices);
        settings.finish_with_lock(&notices, || {
            Err(tsremote_platform::PlatformError::AccessDenied(
                "LockWorkStation".into(),
            ))
        });
        assert!(!settings.lock_on_end);
        assert!(std::iter::from_fn(|| received.try_recv().ok()).any(|notice| matches!(notice, AgentMessage::DesktopSettingsFailed { reason } if reason.contains("LockWorkStation"))));
    }

    #[test]
    fn power_can_be_disabled_even_when_display_recovery_is_unavailable() {
        let mut settings = DesktopSettings {
            lease: Err("display recovery is unavailable".into()),
            sleep: None,
            prevent_sleep: true,
            lock_on_end: false,
            speaker_mute: None,
        };
        let (notices, mut received) = tokio::sync::mpsc::unbounded_channel();
        settings.configure(
            DesktopConfigure {
                display: 0,
                mode: None,
                restore_mode: false,
                prevent_sleep: false,
            },
            0,
            &notices,
        );
        assert!(!settings.prevent_sleep);
        while let Ok(notice) = received.try_recv() {
            if let AgentMessage::DesktopSettingsFailed { reason } = notice {
                assert!(!reason.contains("display recovery is unavailable"));
            }
        }
    }
}
