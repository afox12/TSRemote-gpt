//! Optional signed virtual display driver, embedded so service installs are offline.
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
use windows::core::PCWSTR;

const SCRIPT: &str = include_str!("../../../installer/scripts/install-virtual-display.ps1");
const DRIVER: &[u8] = include_bytes!("../../../installer/vendor/VirtualDisplayDriver-25.7.23.zip");
static INSTALL: Mutex<()> = Mutex::new(());

fn ps_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn install_source(zip: &str, result: &str) -> String {
    // The script itself travels as an immutable command-line argument. Only the
    // signed, hash-pinned ZIP is read from writable staging; no script-file race.
    format!(
        "& {{\n{SCRIPT}\n}} -SourceZip {} -ResultPath {}",
        ps_literal(zip),
        ps_literal(result)
    )
}

/// Install on THIS computer. Remote services pass false, so a non-elevated
/// background returns an actionable error rather than showing UAC in session 0.
pub fn install(allow_elevation: bool) -> std::result::Result<String, String> {
    let _guard = INSTALL
        .try_lock()
        .map_err(|_| "该电脑正在安装虚拟屏，请稍候。".to_owned())?;
    let elevated = crate::security::is_elevated();
    if !elevated && !allow_elevation {
        return Err("被控端后台没有管理员权限。请在被控端首页的“本机状态与后台管理”安装虚拟屏，或安装并启动新版 Windows 服务后重试。".into());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("tsremote-vdd-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&directory).map_err(|e| format!("无法准备虚拟屏安装：{e}"))?;
    let mut installer_may_be_running = false;
    let result = (|| {
        let zip = directory.join("driver.zip");
        let report = directory.join("result.txt");
        std::fs::write(&zip, DRIVER).map_err(|e| format!("无法读取内置虚拟屏安装包：{e}"))?;
        let source = install_source(&zip.to_string_lossy(), &report.to_string_lossy());
        let bytes: Vec<u8> = source.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let args = vec![
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-EncodedCommand".into(),
            encoded,
        ];
        let powershell = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let success = if elevated {
            let mut child = Command::new(&powershell)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(0x0800_0000)
                .spawn()
                .map_err(|e| format!("无法启动被控端虚拟屏安装：{e}"))?;
            installer_may_be_running = true;
            let started = Instant::now();
            loop {
                if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                    installer_may_be_running = false;
                    break status.success();
                }
                if started.elapsed() >= Duration::from_secs(180) {
                    // Driver updates must finish their own rollback/cleanup.
                    // The script holds a machine-wide mutex until it exits.
                    return Err("虚拟屏安装超过 180 秒，安装进程可能仍在运行；已保留其安装文件。请稍后刷新，或在被控端检查设备管理器后重试。".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        } else {
            let outcome =
                crate::elevate::run_elevated(&powershell, &args, Duration::from_secs(180));
            installer_may_be_running = outcome.is_err();
            if matches!(&outcome, Err(crate::PlatformError::Timeout(_))) {
                return Err("虚拟屏安装超过 180 秒，管理员安装进程可能仍在运行；已保留其安装文件。请稍后刷新，或在被控端检查设备管理器后重试。".into());
            }
            match outcome.map_err(|e| e.to_string())? {
                crate::elevate::ElevatedOutcome::Exited(code) => code == 0,
                crate::elevate::ElevatedOutcome::Declined => {
                    return Err("已取消管理员授权，未安装虚拟屏。".into());
                }
            }
        };
        let detail = std::fs::read_to_string(report).unwrap_or_default();
        if success {
            Ok(format!(
                "虚拟显示驱动已安装并创建设备；正在刷新显示屏列表。{}",
                if detail.contains("reboot") {
                    "Windows 要求重启后使用。"
                } else {
                    "可在“被控端显示设置”选择虚拟屏和分辨率。"
                }
            ))
        } else {
            Err(format!(
                "虚拟显示驱动安装失败：{}",
                if detail.trim().is_empty() {
                    "安装进程未提供结果，请查看 Windows 设备管理器。"
                } else {
                    detail.trim()
                }
            ))
        }
    })();
    if !installer_may_be_running {
        let _ = std::fs::remove_dir_all(directory);
    }
    result
}

/// Active virtual adapters in this interactive session. EnumDisplayDevices
/// includes indirect display adapters even when DXGI's default GPU does not.
pub fn active_display_names() -> Vec<String> {
    let mut names = Vec::new();
    for index in 0..128 {
        let mut device = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: output structure is initialized with its size; no input pointer.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) }.as_bool() {
            break;
        }
        let text = |v: &[u16]| {
            String::from_utf16_lossy(&v[..v.iter().position(|&c| c == 0).unwrap_or(v.len())])
        };
        let description = text(&device.DeviceString).to_ascii_lowercase();
        let id = text(&device.DeviceID).to_ascii_lowercase();
        if device.StateFlags.0 & 1 != 0
            && (id.contains("mttvdd")
                || description.contains("virtual display driver")
                || description.contains("ts remote virtual"))
        {
            names.push(text(&device.DeviceName));
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_installer_is_offline_pinned_and_registers_the_root_device() {
        assert!(DRIVER.starts_with(b"PK"));
        assert_eq!(DRIVER.len(), 132118);
        assert!(SCRIPT.contains("SetupDiCallClassInstaller(0x19"));
        assert!(SCRIPT.contains("UpdateDriverForPlugAndPlayDevicesW"));
        assert!(
            SCRIPT.contains("E24210692B442B39AF763536330CE78B423F19342B7A7792C26DE3944E418B3A")
        );
        let source = install_source("C:\\tmp\\O'Neil.zip", "C:\\tmp\\result.txt");
        assert!(source.contains("'C:\\tmp\\O''Neil.zip'"));
        assert!(source.contains("-ResultPath"));
        // CreateProcess permits at most 32767 UTF-16 characters; include base64 expansion.
        assert!(source.encode_utf16().count() * 8 / 3 + 200 < 32767);
    }
}
