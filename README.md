# tosvg — AutoCAD 剪切板 DXF 自动转 SVG

后台常驻监听 Windows 剪切板：当你复制 CAD 图形后，程序自动识别并将其转换为 SVG，再写回剪切板。

支持两种复制来源：

1. **CADCraft / 看图软件等**：剪切板里是纯文本 ASCII DXF（约 97 万字符），直接解析；
2. **AutoCAD 原生 `Ctrl+C`**：剪切板里是 OLE 嵌入对象（`Embed Source` / `AutoCAD.r22` 等）外加一张预览位图，
   里面 `AutoCAD.rXX` 格式保存了本次复制生成的临时 DWG 路径。程序会自动调用 AutoCAD 自带的命令行内核
   `accoreconsole.exe` 把该临时 DWG 导出为 ASCII DXF，再走同一条 DXF → SVG 流程（需本机安装 AutoCAD 2013+，
   一般 2 秒左右完成；输出同样是矢量 SVG，不是把预览位图转成图片）。

## 安装

1. 下载 `tosvg-Setup-0.2.0.exe`（GitHub Releases 或仓库 `dist/` 目录）；
2. 双击运行安装向导，默认安装到当前用户目录 `%LOCALAPPDATA%\Programs\tosvg`，**无需管理员权限**；
3. 安装向导可选择：开机自动启动、创建桌面 / 开始菜单快捷方式、安装完成后立即运行（默认全部勾选）；
4. 安装后右下角通知区域出现 `tosvg` 图标即表示后台监听已启动；「设置 → 应用」或「控制面板 → 程序和功能」可卸载。

> 安装包为自编译版本，未做商业代码签名，首次运行可能出现 Windows SmartScreen「已保护你的电脑」提示，点「更多信息 → 仍要运行」即可。

静默安装 / 卸载（脚本用）：

```powershell
.\tosvg-Setup-0.2.0.exe --silent                 # 静默安装，默认选项
.\tosvg-Setup-0.2.0.exe --silent --dir=D:\Apps\tosvg
& "$env:LOCALAPPDATA\Programs\tosvg\unins.exe" --uninstall --silent
```

卸载只删除程序文件、快捷方式、开机自启项与安装目录；配置、日志和已转换的 SVG 保留在 `%LOCALAPPDATA%\tosvg`。

## 成品与源码结构

- `dist/tosvg-Setup-0.2.0.exe` — 单文件安装包（GUI 安装向导 + 卸载程序，内嵌 `tosvg.exe`）
- `src/` — 主程序 Rust 源码；`installer/` — 安装 / 卸载程序源码（原生 Win32，无外部运行时依赖）
- `sample/example.dxf` — CADCraft 复制出的 DXF 文本样例（1417 个实体）
- `sample/autocad-clip.dwg` — AutoCAD 原生复制时生成的临时 DWG（从剪切板 OLE 对象里提取）
- `sample/example.svg` — 转换结果（1417 个实体，约 600 KB，耗时约 50 ms）
- `sample/example_preview.png` — 转换结果的渲染预览

## 使用

```powershell
# 1) 后台常驻监听（当前会话）
.\tosvg.exe

# 2) 开机自启：写入 HKCU\Software\Microsoft\Windows\CurrentVersion\Run 并立即启动
.\tosvg.exe --install

# 3) 停止后台监听
.\tosvg.exe --stop

# 4) 取消开机自启
.\tosvg.exe --uninstall

# 5) 立即转换当前剪切板里的 DXF 文本或 AutoCAD 复制对象（测试/脚本用）
.\tosvg.exe --once

# 6) 文件转换（不经过剪切板）：输入可以是 .dxf 或 .dwg
.\tosvg.exe --convert sample\example.dxf -o out.svg
.\tosvg.exe --convert sample\autocad-clip.dwg -o out.svg

# 7) 前台调试，日志同时输出到控制台
.\tosvg.exe --daemon --verbose
```

工作方式：

1. 后台每 200 ms 用 `GetClipboardSequenceNumber` 检查剪切板是否变化；
2. 变化时判断内容类型：
   - `CF_UNICODETEXT` 以 `0 / SECTION / 2 / HEADER|ENTITIES` 开头 → 判定为 DXF 文本（其他文本忽略）；
   - 存在 `AutoCAD.rXX` 格式（如 `AutoCAD.r22`）→ 判定为 AutoCAD 原生复制，从格式数据里取临时 DWG 路径，
     调用 `accoreconsole.exe /i in.dwg /s export.scr` 导出 DXF（脚本内容为 `DXFOUT`），再继续第 3 步；
   - 其他（普通文本、图片、已经转换后的结果）直接忽略；
3. 解析 DXF 并生成 SVG（约 45 ms / 千余实体；AutoCAD 来源额外有约 1.8 s 的 accoreconsole 启动与导出）；
4. 写回剪切板（一次事务内写入，**不写入纯文本**，避免 WPS 把 SVG 源码当文字粘贴）：
   - `image/svg+xml`（注册的自定义剪切板格式）：UTF-8 的 SVG 源码，**矢量**，交给支持 SVG 的程序；
   - `CF_HDROP`：指向已保存的 `.svg` 文件；
   - `PNG`（注册格式）与 `CF_DIB`（32 位位图）：**默认不写**。在「输出设置」勾选「写入剪切板位图」后，
     才会额外生成白底栅格图（宽度默认 2400 px）并另存同名 `.png`，供 WPS / Word / 画图等按「图片」粘贴。
5. SVG 保存在输出目录 `%LOCALAPPDATA%\tosvg\out\clip-<UTC时间>.svg`（默认保留最近 60 份，超出自动清理最早的；
   开启位图时同名 `.png` 也各自保留；输出目录 / 宽度 / 保留数量都可在「输出设置」里改）。

为什么之前粘到 WPS 是文字：WPS 文字/表格在剪切板里同时有文本和图片时默认优先粘文字，
而旧版把 SVG 源码作为 `CF_UNICODETEXT` 写了进去，WPS 也不认 `image/svg+xml` 的图片格式，
于是粘出来就是一整段 `<svg>…` 代码。现在去掉文本格式，并默认提供矢量 SVG + 文件拖放；
若使用的软件只认位图，可在「输出设置」里勾选「写入剪切板位图」。

注意：同一时间只允许一个实例运行（命名互斥体）。日志在 `%LOCALAPPDATA%\tosvg\tosvg.log`（UTF-8）。
复制普通文本不会触发任何动作。

## 托盘图标

后台运行时任务栏右下角通知区域有一个 `tosvg` 图标（Windows 11 新图标默认收在「^」溢出区里，
点开即可看到，也可以从任务栏设置里把它拖到外面常驻）：

| 操作 | 行为 |
| --- | --- |
| 鼠标悬停 | 显示 `tosvg · 正在监听剪贴板：DXF → SVG`（暂停时显示已暂停） |
| 左键单击 | 立即把当前剪贴板里的 DXF 文本或 AutoCAD 复制对象转成 SVG（不依赖自动触发） |
| 右键菜单 → 立即转换当前剪贴板 | 转换当前剪贴板里的 DXF 文本或 AutoCAD 图形；若剪贴板已是图片/普通文本会弹窗说明，不会再「点了没反应」 |
| 右键菜单 → 重新转换上次的图形 | 用上一次成功转换的 DXF 原文（缓存在 `%LOCALAPPDATA%\tosvg\last.dxf`，AutoCAD 来源存的是 accoreconsole 导出的 DXF）按当前输出设置重新生成并写回剪切板；改完输出目录/位图宽度后用它重新出图 |
| 右键菜单 → 打开输出目录 | 打开当前输出目录（默认 `%LOCALAPPDATA%\tosvg\out`） |
| 右键菜单 → 输出设置… | 打开设置窗口：输出目录、位图宽度、保留文件数、是否写位图（见下） |
| 右键菜单 → 查看日志 | 用记事本打开 `tosvg.log`（记事本不可用时退回系统默认程序） |
| 右键菜单 → 暂停监听 / 已暂停监听（点击恢复） | 暂停期间复制 DXF 不会自动转换；暂停时菜单项前带勾并弹出气泡提示 |
| 右键菜单 → 退出（结束进程） | **真正退出**：销毁托盘窗口、移除图标、通知监听线程停止并 join，整个进程结束 |
| 自动转换成功 / 失败 | 弹出气泡提示（实体数、用时、SVG 保存路径 / 错误原因） |

每个菜单动作都会写一行日志（`%LOCALAPPDATA%\tosvg\tosvg.log`），方便确认是否真正执行；
需要明确提示的情况（当前剪贴板不是 DXF、没有上次图形、转换失败）会弹窗，而不是只发容易被系统屏蔽的气泡。

## 输出设置

托盘右键 →「输出设置…」打开设置窗口，保存后立即生效（无需重启），也写入
`%LOCALAPPDATA%\tosvg\config.ini`（可直接编辑该文件，重启程序生效）：

| 设置项 | 默认 | 说明 |
| --- | --- | --- |
| 输出目录 | `%LOCALAPPDATA%\tosvg\out` | 转换出的 `.svg` / `.png` 保存位置，可点「浏览…」选择；目录不存在会自动创建 |
| 位图宽度 | `2400` | 剪切板位图长边像素数（400 – 12000）；600 mm 宽图纸下 2400 ≈ 100 DPI |
| 保留文件 | `60` | 输出目录中 `svg` / `png` 各自保留最近多少份（1 – 999），超出后清理最早的 |
| 写入剪切板位图 | 关 | 默认只写矢量 `image/svg+xml` 与 `.svg` 文件；勾选后额外栅格化并写入 `PNG` / `CF_DIB`，供 WPS、Word 等只认位图的软件按图片粘贴 |
| 保留图纸粗线 | 关 | 勾选后按 DXF 原线宽渲染（0.5 mm 等粗线会显示出来）；不勾选则所有线条统一细线（线宽上限 0.25 mm） |
| 保留图层颜色 | 关 | 默认全部（含文字、填充、MTEXT 内联颜色）输出黑色；勾选后按图层/实体颜色显示 |
| `accoreconsole`（仅 config.ini） | 自动查找 | AutoCAD 原生复制时调用的 `accoreconsole.exe` 路径；留空时自动在 `%ProgramFiles%\Autodesk\AutoCAD *\` 中查找最新版本，也可用环境变量 `TOSVG_ACCORE` 指定 |

`tosvg --stop` 走的是同一套退出路径：停止事件 → 后台线程退出 → 托盘窗口销毁 → 进程结束，
不会留下空壳进程。

## 关于内容里的 `?`

你这次复制的内容里中文全部是 `?`（例如 `????`、`????? W=0.2`）：这是 AutoCAD 以 ANSI_1252
DXF 写入剪切板时字符已经丢失，不是转换造成的。若以后 AutoCAD 复制出的 DXF 包含正常 Unicode
字符，转换器会原样保留并渲染（字体回退 `SimSun / Microsoft YaHei`）。

## 支持的 DXF 内容

- 实体：`LINE`、`CIRCLE`、`ARC`、`LWPOLYLINE`（含 bulge 圆弧、闭合、宽度）、`SPLINE`
  （B 样条 de Boor 求值）、`SOLID/TRACE`、`TEXT`、`MTEXT`、`INSERT`（块、缩放、旋转、镜像、嵌套）、
  `DIMENSION`（渲染匿名块 `*D*`）、`LEADER`（含箭头）、`HATCH`（SOLID 实心填充 + 图案填充）。
- 图案填充：解析 `52/53/43..46/78/79/49` 图案线定义，用 SVG `<pattern>` + `clipPath` 渲染，
  支持虚线/点状图案（ANSI31/36/37、ANGLE 等）。
- 样式：ACI 256 色表、TrueColor(420)、`ByLayer`、`ByBlock`、块内 0 层的图层继承、
  线宽(370，1/100 mm，渲染上限 0.25 mm，避免 0.5 mm 加粗线干扰)、线型(49 虚线段，`*LTSCALE`/48 比例)、
  不打印图层（Defpoints 等）跳过；完全重复的描边路径（几何/颜色/线宽/虚线相同）只输出一次，
  防止重复线段因抗锯齿叠加而变黑变粗。
- 文字：
  - `TEXT`：对齐方式 72/73、11/21 对齐点、旋转、宽度因子；`Fit/Aligned`（72=3/5）按 p10→p11 实际宽度适配：
    固定用 Arial 字族并在 `transform` 里做横向缩放（`scale(sx 1)`）精确压/拉到目标宽度，
    不用 WPS 会忽略的 `textLength` / `letter-spacing`（否则退回字体自然宽度会冲出表格边框）；
    普通文字拉丁字族用 Segoe UI Light（`font-weight=300`）模拟 SHX 单线细字体，宽度因子同样用横向缩放；
    `%%d/%%p/%%c/%%u/%%o` 及 `\U+XXXX` 转义。
  - `MTEXT`：`\P` 换行、`\H` 字高因子、`\C`/`\c` 颜色、`\S` 堆叠、`{}` 状态栈、`\f` 字体，
    按参考宽度 41 自动折行，9 种附着点(71)、行距(44)、旋转(50)；套用文字样式的宽度因子（STYLE 组码 41，
    例如「研发标准」样式的 0.7）做横向缩放。
- 坐标：按实体实际几何计算包围盒，Y 轴翻转，输出白底 SVG（`width/height` 带 mm 单位），
  画布四周只留约 0.2%（最小 0.5 mm）的窄出血边，避免白边过大。

## 已知局限

- AutoCAD 原生复制的转换依赖本机安装的 AutoCAD 2013+（提供 `accoreconsole.exe`）；没有安装时
  会记录日志并弹出失败提示，可在 AutoCAD 里用 `DXFOUT` 导出 DXF 后用 `--convert` 转换。
- 面向 AutoCAD `COPYCLIP` 的 ASCII DXF（`ENTITIES` + `BLOCKS`），不是通用 DXF 导入器；
  二进制 DXF、3D 实体、OLE/IMAGE/VIEWPORT、渐变填充、`POLYLINE`/`VERTEX`、`ATTRIB` 不渲染。
- 图案填充依赖 SVG `<pattern>` 与 `clipPath`：浏览器、Inkscape、现代 Office 正常；
  个别不支持 pattern 的旧软件可能看不到填充线（但边界/其余图形正常）。
- 文本宽度按字符估算（CJK 1.0em、ASCII 0.58em），极端字体的居中/包围盒可能有细微偏差；
  实心填充的多段线宽按最大宽度描边近似。

## 构建

需要 Rust 工具链（MSVC 或 GNU 目标均可）与 MinGW 的 `windres`（嵌入图标 / 版本信息资源）。

```powershell
# 一键构建主程序 + 安装包（产物：tosvg.exe 与 dist\tosvg-Setup-<版本>.exe）
.\build-setup.cmd

# 或手动分步：
cargo build --release
copy target\release\tosvg.exe installer\payload\tosvg.exe
cargo build --release --manifest-path installer\Cargo.toml
copy installer\target\release\tosvg-setup.exe dist\tosvg-Setup-0.2.0.exe
```

依赖 `windows-sys 0.59`（Win32 剪切板 / 内存 / 线程 / 注册表 / 托盘窗口 API）与 `resvg 0.51`
（SVG 栅格化为 PNG / DIB）。代码结构：

| 文件 | 作用 |
| --- | --- |
| `src/main.rs` | CLI、后台监听线程、单实例互斥、停止事件、开机自启、日志、输出文件管理 |
| `src/tray.rs` | 系统托盘图标、隐藏窗口与消息循环、右键菜单、气泡通知、打开目录/日志 |
| `src/settings.rs` | 配置读写（`config.ini`）与「输出设置」窗口（Win32 控件、目录选择） |
| `src/dxf.rs` | ASCII DXF 解析（HEADER / TABLES / BLOCKS / ENTITIES） |
| `src/render.rs` | DXF → SVG 渲染器（变换栈、实体、文字、填充图案） |
| `src/raster.rs` | SVG → PNG / CF_DIB 位图（粘贴到 WPS 等按图片处理） |
| `src/clip.rs` | Windows 剪切板读写（`image/svg+xml`、PNG、CF_DIB、`CF_HDROP`），以及识别 DXF 文本 / AutoCAD OLE 复制 |
| `src/autocad.rs` | AutoCAD OLE 复制支持：从 `AutoCAD.rXX` 取临时 DWG，调用 `accoreconsole.exe` 导出 DXF |
| `installer/` | 安装 / 卸载程序：图形安装向导、静默安装、快捷方式、卸载信息写入、开始菜单与桌面图标 |
| `build-setup.cmd` | 一键构建主程序与安装包的批处理脚本 |
