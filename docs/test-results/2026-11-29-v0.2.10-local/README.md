# TS Remote 0.2.10 — 本机验证记录（2026-11-29）

范围为单台 Windows x64、真实桌面采集、隔离 Windows 剪贴板与本机 QUIC 回环。未执行驱动安装、UAC、现有服务安装/升级、物理显示拓扑修改、防火墙或 Tailscale 设置变更。

运行 `installer/scripts/build.ps1 -Zip`，设置 `TSREMOTE_REQUIRE_CODEC=1`、`TSREMOTE_REQUIRE_DISPLAY=1`，要求实际编解码器和可采集桌面可用。Rust/Cargo 1.100.0，目标为 `x86_64-pc-windows-msvc`。

| 检查 | 结果 |
|---|---|
| 格式检查 | PASS |
| 工作区所有目标 Clippy，警告视为错误 | PASS |
| 完整工作区测试 | PASS：571 通过，0 失败，6 忽略 |
| 虚拟屏安装包/签名与卸载安全检查 | PASS；未执行安装/卸载 |
| Release 与 ZIP | PASS：EXE 24,452,608 字节，ZIP 9,713,765 字节 |
| 解压文件清单、逐项哈希与 Release 一致性 | PASS：13 个文件 |
| 解压 EXE 的隔离后台/agent 启动与正常退出 | PASS：均为 0.2.10，IPC 2，回环监听和 agent 就绪，正常退出 |

本地交付为 `dist/TSRemote-0.2.10-x64/tsremote.exe` 与
`dist/TSRemote-0.2.10-x64.zip`；源码和去除本机路径的验证记录交付至
`origin/develop`，未创建版本标签或 GitHub Release。

ZIP SHA-256：`f3f4134617068091b0ee05dea1bd1b4c7761b25e42347530364fb1e0cbe48502`。

6 项忽略项包括 5 项真实 Tailscale 环境测试和 1 项需要交互式 Explorer 通知区域的托盘生命周期测试。回环结果不能视为双机或真实 Tailscale 路径验收。

## 本轮回归覆盖

- 多屏合成保留负坐标并限制图像尺寸/内存；分离窗口进入实际远控绘制流程。行为测试检查分离请求被处理，几何测试检查裁剪和输入坐标。未执行真实多显示器窗口拖动验收。
- 根据实际捕获屏决定合成裁剪，防止“仅虚拟屏”之后二次裁剪；后续画质调整和重连保留已确认目标。显示拓扑变化定时刷新，每个显示器的临时模式缓存独立读取。
- Win/Ctrl/Shift 快捷键与按键释放逻辑、隔离剪贴板、粘贴同步先于按键、空/非文本/超限/NUL 内容拒绝粘贴，并保留释放事件。实际交互式 Win+V 与双机剪贴板仍需验收。
- 软件 H.264 解码器低延迟参数读回，以及首个 IDR 无需第二帧即可输出的回归；原有高低码率画质、往返和拥塞恢复测试保留。
- 实际回环 QUIC 验证显示设置和状态消息双向传输，并拒绝无画面、停止后、反向及缺少键鼠权限的配置请求。未协商 HOST_DISPLAYS 的连接不接受全桌面请求。
- IPC 2 订阅通过实际后台管道测试：旧订阅、IPC 1 和未来版本拒绝，正确版本可接收事件；GetStatus 继续供旧后台升级探测。最低后台升至 0.2.10，旧 Agent 由 IPC 握手拒绝。
- 安装脚本检查固定包哈希、目录签名和原生声明布局；纯结果分支测试覆盖已装同版驱动的 259、初次安装失败、真实错误码与重启标志，无驱动 API 执行。

## 已知范围

当前新增/删除虚拟显示器、修改 Windows 系统缩放会报告未支持。“仅虚拟屏”只采集已有虚拟显示器，未关闭物理屏。没有通过重载驱动实现动态增删，也没有分析或复刻 UU 远程私有传输协议。

真实驱动安装及重启/蓝屏问题、物理多屏输入与显示拓扑、不同 GPU 硬件编解码，以及双机 LAN/Tailscale/DERP 的帧率和端到端延迟均为 PENDING_TEST。

完整构建/回归输出见 [regression-and-build.txt](regression-and-build.txt)，安装脚本检查见 [installer-checks.txt](installer-checks.txt)，解压包结果与哈希见 [package-verification.json](package-verification.json)。路径与进程本机信息在归档前去除。
