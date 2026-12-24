# winv-rs

纯 Rust 原生绘制的 Windows 11 `Win+V` 剪贴板增强工具。

还原 Windows 11 原生 Fluent Acrylic（亚克力）浮层风格与交互体验，**零 WebView2 / Electron 依赖**，单文件仅 **~1.6 MB**，后台驻留内存约 **2 MB Private / 13 MB Working Set**，并补齐关机持久化、图片/文件支持、超链接一键直达与即时搜索筛选等实用能力。

---

## 核心特性

- **原生 Windows 11 Fluent UI**
  - 使用 `Direct3D 11 + DirectComposition + Direct2D 1.1 + DirectWrite + WIC` 纯原生渲染
  - 支持 Windows 11 原生 Acrylic 亚克力材质（`DWMSBT_TRANSIENTWINDOW`）与圆角阴影（`DWMWCP_ROUND`）
  - 实时同步系统浅色/深色主题与 Accent Color 强调色，完整支持多显示器与 Per-Monitor V2 高 DPI
  - 延迟初始化 GPU 渲染器，隐藏弹窗时自动释放缩略图显存并执行 `IDXGIDevice3::Trim()` 与工作集裁剪
- **关机重启不丢失**
  - 使用内嵌 SQLite（WAL 模式 + `synchronous=NORMAL`）持久化保存至 `%LOCALAPPDATA%\WinVRs\history.db`
  - 监听系统关机事件（`WM_QUERYENDSESSION` / `WM_ENDSESSION`）自动执行 WAL checkpoint 落盘
  - 支持右键托盘/设置菜单一键开启「开机自动启动」（`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`）
- **文本、图片、文件全格式支持**
  - **文本**：自动提取超链接、多行预览、按内容 SHA-256 自动去重置顶
  - **图片**：支持 `PNG` / `CF_DIBV5` / `CF_DIB` 采集并按 SHA-256 无损落盘至 `images/<hash>.png`，写回时同时提供 `PNG` 与 `CF_DIB` 保证兼容微信/画图/Office/浏览器
  - **文件**：支持 `CF_HDROP` + `Preferred DropEffect`，可直接粘贴文件或点击卡片“打开所在目录”在资源管理器中定位
  - **隐私保护**：自动识别并忽略密码管理器写入的 `ExcludeClipboardContentFromMonitorProcessing` 与 `CanIncludeInClipboardHistory = 0` 剪贴板内容
- **超链接直接打开**
  - 自动解析文本中的 `http://`、`https://`、`ftp://`、`mailto:` 链接（正确处理中英文句尾标点与成对括号）
  - 卡片下方提供可点击强调色链接胶囊，一键用默认浏览器直达打开，**不覆盖剪贴板、不误触发粘贴**；含多条链接时右键卡片可逐条打开
- **无感接管 `Win+V` 与快捷操作**
  - 低级键盘钩子（`WH_KEYBOARD_LL`）接管 `Win+V` 并抑制开始菜单误弹出
  - 弹窗后直接打字即可即时搜索，支持分类筛选（全部 / 文本 / 图片 / 文件 / 链接）

---

## 快捷键一览

| 快捷键 | 功能 |
| :--- | :--- |
| `Win + V` | 呼出 / 关闭剪贴板面板 |
| 直接打字 / `Ctrl + F` | 聚焦并实时搜索历史记录（支持文本、URL、文件名、来源应用） |
| `↑` / `↓` | 上下切换选中卡片 |
| `Enter` | 粘贴选中项到先前窗口 |
| `Ctrl + Enter` | 直接打开选中项的超链接 / 在资源管理器中定位文件 |
| `Ctrl + P` | 置顶 / 取消置顶选中项（置顶项不会被“全部清除”删除） |
| `Delete` | 删除选中项（搜索框为空时） |
| `Esc` | 清空搜索词，再次按下关闭面板 |
| 卡片右键 | 打开操作菜单（粘贴、逐条打开多链接、直接打开文件、定位目录、置顶、删除） |

---

## 下载与使用

1. 前往 [Releases](https://github.com/ackd7/winv-rs/releases) 下载最新的 `winv-rs.exe`。
2. 双击直接运行，程序将静默驻留在任务栏右下角托盘。
3. 按 `Win + V`（或左键点击托盘图标）呼出剪贴板面板；右键托盘图标可勾选「开机自动启动」或打开历史数据目录。

> 提示：如需避免系统自带剪贴板历史占用资源，可在 Windows `设置 -> 系统 -> 剪贴板` 中关闭系统自带剪贴板历史（不关闭也可正常拦截使用）。

---

## 本地构建

需要 Windows 11 + Rust (`stable-x86_64-pc-windows-msvc`)：

```powershell
cargo test -- --test-threads=1
cargo build --release
# 输出：target\release\winv-rs.exe
```

---

## 项目结构

```text
src/
├── main.rs            # 无控制台 GUI 入口、单实例互斥与唤醒
├── lib.rs             # 核心库模块导出
├── model.rs           # 剪贴板条目数据模型
├── url.rs             # 超链接提取与标点/括号精确裁剪
├── storage.rs         # SQLite (WAL) + SHA-256 图片磁盘持久化
├── image_codec.rs     # PNG <-> DIB/DIBV5 无损编解码
├── clipboard.rs       # Win32 剪贴板监听读写、隐私过滤、自写入保护
├── hotkey.rs          # WH_KEYBOARD_LL 全局 Win+V 拦截
├── paste.rs           # 前景窗口焦点恢复 + SendInput Ctrl+V
├── win_util.rs        # Shell 直达打开、开机自启、系统主题/强调色、多屏定位
└── ui/
    ├── theme.rs       # Windows 11 Fluent 浅/深色配色与 DPI 换算
    ├── layout.rs      # 364x460 DIP 纯布局与命中测试引擎
    ├── tray.rs        # 系统托盘程序化图标与原生右键菜单
    ├── renderer.rs    # D3D11 + DirectComposition + Direct2D + DirectWrite + WIC 渲染器
    └── window.rs      # Win32 主窗口、DWM Acrylic 特效与消息循环
```

## License

[MIT](LICENSE)
