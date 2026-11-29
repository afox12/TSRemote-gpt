# TS Remote 0.2.9 — 本机验证记录（2026-11-29）

范围：本机 Windows x64 构建、真实桌面采集和隔离回环。未安装驱动、修改显示拓扑、安装或升级现有 Windows 服务，也未改变防火墙和 Tailscale 设置。

环境：单台 Windows 11 Pro 10.0.26300 x64，Rust/Cargo 1.100.0，目标 `x86_64-pc-windows-msvc`，Tailscale 1.104.7。回环使用 127.0.0.1，不是双机或 Tailscale 路径验收。

## 本轮最终检查

执行 `installer/scripts/build.ps1 -Zip`，并设置 `TSREMOTE_REQUIRE_CODEC=1`、`TSREMOTE_REQUIRE_DISPLAY=1`，将编码器或可采集桌面不可用视为失败。

| 检查 | 结果 |
|---|---|
| `cargo fmt --all --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS |
| `cargo test --workspace --locked` | PASS：555 通过，0 失败，6 忽略 |
| 虚拟屏安装包及卸载安全静态检查 | PASS；未执行安装或卸载 |
| x64 Release 与 ZIP | PASS：`tsremote.exe` 23,836,160 字节，ZIP 9,529,080 字节 |
| 解压包独立检查 | PASS：13 个文件、逐项哈希与清单、Release EXE 一致性及 `--version` |
| 解压 EXE 隔离服务与 agent | PASS：均为 0.2.9，监听回环、agent 连接成功，正常关闭后无测试服务或 agent 残留 |

6 项忽略项分别是 5 项真实 Tailscale 环境测试与 1 项需要交互式 Explorer 通知区域的托盘生命周期测试。主要功能覆盖仍以单机与隔离回环为限。

本地交付：`dist/TSRemote-0.2.9-x64/tsremote.exe` 和 `dist/TSRemote-0.2.9-x64.zip`。没有创建 MSI、版本标签或 GitHub Release。

ZIP SHA-256：`f9493d041cd9728c38da9df7ba88a3de9227e5d7465ae9d062d5cfc72786934c`。

完整构建与测试输出见 [regression-and-build.txt](regression-and-build.txt)，安装脚本检查见 [installer-checks.txt](installer-checks.txt)，包文件哈希和隔离进程运行结果见 [package-verification.json](package-verification.json)。已删除本机用户目录和测试数据目录等信息。

## 修复与回归范围

- 首页安装明确针对本机；远控安装经协议发往被控端，要求当前 IPC 连接持有画面及被控端授权。安装过程、失败原因和结果在界面显示。
- 内置固定哈希的签名驱动包；安装脚本注册根枚举设备，重复安装通过系统级互斥串行保护，等待超时保留仍运行进程所需文件。
- 显示屏分辨率与刷新率菜单的真实点击测试核对当前被控端和目标屏幕。虚拟屏使用同一分辨率路径，驱动设备长期保留，退出时恢复临时模式。
- 编码改用受支持的 CBR，限制编码缓冲；IPC 和解码队列有容量和过期限制，丢失依赖链后请求 IDR，250 ms 节流保留最后一次恢复请求。
- 真实进程验证四个后台同时启动只有一个实例，以及重复主窗口启动退出并发出唤醒通知。隐藏窗口通过 eframe 的逻辑入口处理启动完成和激活。
- 初次完整回归发现 DXGI 首次鼠标通知被当成全黑首帧：元数据为 `LastPresentTime=0`、`AccumulatedFrames=0`，像素全零。修复后所有仅鼠标通知均跳过，原真实桌面内容断言保留；采集模块 9 项及额外连续 5 次首次采集通过。
- 隐藏或最小化时释放远端按键和鼠标，停止麦克风；主窗口隐藏不打断仍聚焦的远控子窗口。真实隐藏逻辑入口的 4 项定向测试通过。
- 最终回归曾发现旧静态码流测试依赖“第 8 帧已稳定”的假设。固定相同输入的诊断显示，CBR 初始参考图细化约 11 帧后趋稳，随后约 360 字节/帧。回归改为两秒固定输入、至少解码 58/60 帧、末秒全部 30 帧均小于首 IDR 的四分之一，原画质和首帧压缩断言保留。完整 codec 往返 6 项及独立连续 3 次桌面往返均通过，未改生产编码逻辑。
- 继续全量回归时，GUI 恢复测试暴露另一个首帧假设：Media Foundation 已接受首 IDR，但尚无图像输出，诊断为 `wanted=1, pictures=1, image=false, error=None`。生产采集在每个 IDR 后已有两帧预热；两项 GUI 回归改为相同序列，保留恢复 IDR、旧 P 帧拦截、精确接收计数及白色画面阈值断言。修正后连续 100 轮、200 项通过，GUI 库测试 93 项全部通过。此次调整仅涉及测试，无需改变生产解码逻辑。

## 编码画质证据

`cargo test -p tsremote-codec --test roundtrip raising_the_bitrate_preserves_more_detail_in_a_changing_desktop --locked -- --nocapture`

同一组高细节动态画面，两个配置各解码 18 帧：

| 请求码率 | 亮度 PSNR | 编码字节数 |
|---|---:|---:|
| 2 Mbps | 13.45 dB | 666,592 |
| 800 Mbps（界面 100 MB/s） | 41.54 dB | 301,257 |

该结果验证较高请求值没有导致细节退化，不代表实际网卡吞吐或真实网络延迟。CBR 和缓冲大小通过编码器 API 读回；B 帧配置为零，但没有直接读回验证。

## 编解码管线基准

Release 示例 `pipeline_bench 3838 1858 1920 60 180 8000000`：Microsoft 软件编码器和解码器，3838×1858 缩为 1920×928，6 帧预热后 180/180 帧解码，墙钟 2.5784 秒，进程 CPU 2.9219 秒，离线吞吐 69.81 fps。转换/编码/解码/RGBA 每帧分别为 5.445/4.542/2.963/1.194 ms。

这是合成画面离线基准，不含桌面截图、网络、GUI 绘制等全应用工作，不能当作双机 60 fps 或公网延迟验收结果。

## 待现场验收

真实驱动安装与 UAC、虚拟显示器创建和显示列表变化、物理多屏分辨率切换、不同 GPU 编解码，以及真实双机 LAN/Tailscale/DERP 的帧率和端到端延迟仍为 PENDING_TEST。本地队列的 120 ms 阈值不是端到端延迟保证；GDI 静态采集仍有截图和像素比较开销。
