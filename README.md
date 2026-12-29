# Agent Usage Desk (Rust)

> **Unofficial Rust port of [shushuyang231/agent-usage-desk](https://github.com/shushuyang231/agent-usage-desk)**
>
> 本项目是 [`shushuyang231/agent-usage-desk`](https://github.com/shushuyang231/agent-usage-desk) 的**非官方 Rust 移植与衍生版本**（遵循 `MITNC-1.0` 协议，见 [LICENSE](LICENSE)）。Codex/Antigravity 日志解析与去重思路、增量 SQLite 缓存结构、基础价格表与本地回环安全模型均源自并致敬原作者；Antigravity Protobuf 协议适配自 [`ccusage v20.0.51`](https://github.com/ccusage/ccusage/tree/v20.0.51/rust/adapters/antigravity)（MIT）。
>
> 本仓库前端界面（HTML / CSS / JS / SVG / 图标与五套主题）均为独立原创实现，**不包含**上游的任何前端代码、第三方插画素材或预编译二进制文件。

本机 AI 编程代理（Codex / Antigravity）用量与费用监控桌面看板，使用 Rust 重构后端与增量索引，并配备**五套纯 CSS/SVG 原创多主题界面**（无任何外部网络请求）。

## 特性
- **完整模型覆盖与计价**（核对日期 `2026-12-29`）：
  - OpenAI：`gpt-6.3-astra` / `gpt-6.2-*` / `gpt-6.1-*` / `gpt-6-*`（含 `>272,000` 输入长上下文阶梯价）、`gpt-5.6-*`、`gpt-5.5*`、`gpt-5.4*`、`gpt-5.3-codex`、`gpt-5.2*`、`gpt-5.1*`、`gpt-5*`
  - Google：`gemini-4-helium`（含 `gemini-helium` / `Gemini Helium (High/XHigh)` 与 ID `1556`/`1559`）、`gemini-4-neon`、`gemini-4-hydrogen`（含 `-control`/`-tiered` 归并）、`gemini-4-argon` / `gemini-4-carbon`（含 `2026-12-01` 调价分段）、`gemini-3.8-flash`（含 `2027-01-01` 分段）、`gemini-3.7/3.6/3.1/3/2.5`
  - Anthropic：`claude-fable-5-2`、`claude-fable-5-1`、`claude-opus-5-5`、`claude-sonnet-5-5`、`claude-opus-4-6/4-5/4`、`claude-sonnet-4-6/4-5/4`、`claude-haiku-4-5`
- **内置五套原创主题**（即时切换、本地持久化记忆）：
  - `obsidian` **曜石**：石墨雾面深色遥测（琥珀 + 冰青，默认）
  - `paper` **宣纸**：暖纸书刊浅色（陶土 + 松石）
  - `phosphor` **荧幕**：终端扫描深色（荧光绿 + 琥珀）
  - `cobalt` **蓝图**：工程网格浅色（钴蓝 + 靛紫）
  - `aurora` **极夜**：柔和暮光深色（薄荷 + 珊瑚）
- **交互与分析**：
  - 全部前端静态资源已嵌入二进制，单文件开箱即用
  - **总览 / 模型 / 项目 / 会话** 四视图下钻、实时搜索、列排序、CSV 导出（含公式注入转义）
  - Token 构成堆叠条、缓存命中率环形仪表、Canvas 堆叠柱状图 + 可开关 7 日均线（支持键盘 `←`/`→`/`Esc`）
  - 来源分布 / 单来源 Top 5 模型分布环形图 + 数据源健康度状态
  - 费用明细弹窗 + **自定义模型单价编辑器**（保存至 `%LOCALAPPDATA%\AgentUsageDesk\pricing-overrides.json`，即时重算无需重扫日志）
- **安全与隐私**：
  - 仅读取本机 Codex（`.jsonl` / 多帧 `.jsonl.zst`）与 Antigravity（`conversations/*.db` 只读 URI）计量元数据，不存储对话正文
  - 回环随机 32 字符 URL 前缀、严格 `Host`/`Origin` CSRF 校验、CSP `default-src 'none'`、`X-Frame-Options: DENY`
- **启动方式**：
  - 若同目录存在 WebView2 宿主 `host\DeskWindow.exe` 则直接拉起原生桌面窗口；否则自动以 Edge/Chrome `--app` 应用窗口（或默认浏览器）打开，无需预置任何二进制依赖。

## 构建与测试
```powershell
cargo test
cargo build --release
```

## 常用参数
- 无参数：启动本地看板并打开桌面窗口
- `--summary`：扫描一次并输出 JSON 统计汇总
- `--no-browser`：仅运行回环 HTTP 服务并在 stdout 打印访问 URL
- `--no-scan`：启动时不自动触发首次扫描
- `--state <dir>` / `--codex-root <dir>` / `--gemini-root <dir>`：自定义数据目录

> **提示**：请勿将项目放在 `%TEMP%`（如 `W:\Temp`）下，以免被系统临时文件清理清空。
