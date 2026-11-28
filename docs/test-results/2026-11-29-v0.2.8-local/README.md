# TS Remote 0.2.8 — 本机验证记录（2026-11-29）

范围：本机 Windows x64 工作区构建与隔离回环测试。没有安装或修改 Windows 服务、驱动、防火墙、Tailscale 设置，也没有进行真实双机验收。

## 自动化与构建

命令：`. .codex/env.ps1; ./installer/scripts/build.ps1 -Zip`

| 检查 | 结果 | 说明 |
|---|---|---|
| 格式 | PASS | `cargo fmt --all --check` |
| Clippy | PASS | 全工作区、全部目标，`-D warnings` |
| 工作区测试 | PASS | `cargo test --workspace --locked`，无失败；需要本机 Tailscale 的测试按配置忽略 |
| Release | PASS | `x86_64-pc-windows-msvc`，单文件 `tsremote.exe`，23,318,016 字节 |
| staging / ZIP 完整性 | PASS | 构建脚本逐文件验证清单和 SHA-256 |
| 独立解压验证 | PASS | 11 个文件；清单哈希全部匹配；解压程序与 Release 构建相同，版本为 `tsremote 0.2.8` |
| 卸载脚本安全检查 | PASS | `installer/tests/uninstall-safety.ps1`，仅执行只读语法、路径和程序解析检查 |

全量测试包含真实进程单机回环：两个隔离服务配对、消息/文件流转及一端观看并控制另一端桌面。该路径使用本机真实桌面、键盘注入、音频及剪贴板；结果不代表真实网络或双机行为。

包路径：`dist/TSRemote-0.2.8-x64`

最终 ZIP SHA-256：`23c52e265154e4a648e04bf460c7899aa84d2ae0e4b932cd0ca2f49e27311476`。该包含 `docs/TESTING_0.2.8.zh-CN.md`。

## 仍待验收

真实双机直连/DERP、Tailscale 实际授权、服务安装和升级、UAC/安全桌面、物理多显示器、不同 GPU 硬件编解码、登录启动实机行为、完整卸载，以及虚拟显示驱动创建与回收仍未通过现场验收。当前构建没有签名虚拟显示驱动，虚拟屏保持不可用。
