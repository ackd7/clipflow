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
- **彻底替代系统 `Win+V`（双重接管机制）**
  - **内核级 `RegisterHotKey` 优先**：开启设置菜单「彻底替代系统原版 Win+V」（或安装版默认勾选）后，通过 Windows 官方 `Explorer\Advanced\DisabledHotkeys` 释放系统热键并由内核级 `RegisterHotKey` 独占 `Win+V`，**即使前台是管理员权限窗口也不会漏弹原版剪贴板**
  - **独立高优先级钩子线程兜底**：未禁用系统热键前（或便携版零注册表模式），`WH_KEYBOARD_LL` 运行在独立 `winv-hotkey` 线程中，彻底隔离 UI/GPU/磁盘操作，杜绝超 300ms 被 Windows 静默摘钩，并自带防连按与快速按键防竞争状态跟踪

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

前往 [Releases](https://github.com/ackd7/winv-rs/releases) 按需选择以下两个版本：

### 1. 安装版（推荐日常使用）
- 下载 `winv-rs-v0.2.1-x86_64-setup.exe` 并运行安装向导（无需管理员权限，默认安装至 `%LOCALAPPDATA%\Programs\WinVRs`）。
- 支持一键创建开始菜单 / 桌面快捷方式、勾选开机自动启动、勾选「彻底替代系统原版 Win+V」，并注册到 Windows 11「已安装的应用」可随时干净卸载（卸载时自动恢复系统原版 `Win+V`）。
- 剪贴板历史保存在 `%LOCALAPPDATA%\WinVRs\history.db`（卸载程序不会误删你的历史数据）。

### 2. 便携版（免安装 / U 盘随身带）
- 下载 `winv-rs-v0.2.1-x86_64-portable.zip`，解压后直接双击 `winv-rs.exe` 即可运行。
- 压缩包内置 `portable.flag` 标记文件（也可通过 `--portable` 启动参数启用），所有历史数据库与图片均保存在程序同目录的 `data\` 文件夹下，不写入系统 `AppData`。

> 提示：程序运行后静默驻留右下角托盘，按 `Win + V` 或左键点击托盘图标即可呼出；如需避免系统自带剪贴板历史占用资源，可在 Windows `设置 -> 系统 -> 剪贴板` 中关闭系统自带剪贴板历史（不关闭也可正常拦截使用）。

---

## 本地构建与打包

需要 Windows 11 + Rust (`stable-x86_64-pc-windows-msvc`)；打包安装版需本机安装 [NSIS](https://nsis.sourceforge.io/)：

```powershell
# 运行单元测试
cargo test -- --test-threads=1

# 仅编译 Release 可执行文件
cargo build --release

# 一键打包「安装版 setup.exe」与「便携版 portable.zip」至 dist/
powershell -ExecutionPolicy Bypass -File scripts\package-release.ps1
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
    ├── layout.rs      # 384x500 DIP 原生布局与命中测试引擎
    ├── tray.rs        # 系统托盘程序化图标与原生右键菜单
    ├── renderer.rs    # D3D11 + DirectComposition + Direct2D + DirectWrite + WIC 渲染器
    └── window.rs      # Win32 主窗口、DWM Acrylic 特效与消息循环
installer/
└── winv-rs.nsi        # NSIS Windows 安装版构建脚本
scripts/
└── package-release.ps1 # 一键打包安装版 + 便携版脚本
```

## License

[MIT](LICENSE)
