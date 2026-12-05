# 图管 · 桌面端

把图片放进一个**连文件被拷走也打不开**的加密图库。手机端 [TuGuan](https://github.com/tengfeizero/TuGuan) 的桌面版本，同一套 `TG01` 加密容器。

> **当前状态**：主流程全部可用 —— 设置主密码 → 解锁 → 导入 → 列表 → 查看器（缩放 / 平移 / 瓦片渲染），
> 外加托盘常驻、空闲自动锁定、防截屏、本机免密（DPAPI）、密码错误节流、MSI 安装包。

## 为什么必须加密

桌面没有 Android 那种应用沙箱：文件就在磁盘上，任何一个程序、任何一个插上 U 盘的人都能读走。所以这里的加密不是「加固项」，而是**唯一防线**。

## 加密结构

```
主密码 ──Argon2id(64 MiB, t=3)──▶ KEK ──AES-GCM──▶ 包裹 32 字节 DEK
                                                      │
                                          DEK ──AES-256-GCM──▶ 每张图片
```

| 部件 | 位置 | 生命周期 |
|---|---|---|
| 主密码 | 只在你脑子里 | — |
| KEK | 内存 | 解锁期间 |
| DEK | `keyring.json` 里的密文 | 解锁期间在内存 |
| 图片 | `images/<id>.img`，`TG01` 容器 | 一直是密文 |
| 本机凭据（可选） | `local-key.bin`，DPAPI 密文 | 一直存在，可随时撤销 |

改密码只需要用新 KEK 重新包裹那 32 字节 DEK，不必重加密整个图库。

锁定 = 把内存里的 DEK 逐字节清零（`zeroize`），并丢弃所有已解码的位图。

## 威胁模型

| 场景 | 结果 |
|---|---|
| 别的程序翻你的 `%APPDATA%` | ❌ 看到的是 `TG01` 密文 |
| 电脑丢了，硬盘被拆下来读 | ❌ 没有主密码解不开 |
| 攻击者拿到全部文件 + `keyring.json` | ❌ 需要爆破主密码，Argon2id 单次 64 MiB |
| 用截屏 / 录屏 / 屏幕共享偷看 | ❌ 窗口被系统排除在捕获之外（画面里根本不出现） |
| 程序运行中被调试 / 内存 dump | ⚠️ 能拿到 DEK —— 任何本地加密都挡不住这个 |
| 你自己忘记主密码 | ❌ 图片永久无法恢复，没有后门 |

最后两条是设计选择，不是缺陷：能恢复的密钥，别人也能恢复。

### 本机免密（默认关闭）

勾选「在这台电脑上免密打开」后，程序会用 **DPAPI**（`CryptProtectData`，用户作用域 + 固定 entropy）把 32 字节 DEK 再包一份存成 `local-key.bin`：

- 换机器、换 Windows 账户、把文件拷到别人的电脑 → ❌ 解不开
- **同一台机器、同一个登录用户**，人已经坐在你的桌面会话里 → ✅ 直接打开

也就是说它换掉的是「每次输密码」，不是「防住坐在你电脑前的人」。接受不了就保持不勾选；勾了想撤销，就在解锁页取消勾选再解锁一次。

## 隐私行为

| 行为 | 说明 |
|---|---|
| 关闭窗口 | **收进托盘**，不退出。托盘菜单「退出」才真正结束 |
| 切到别的窗口 3 分钟 | 自动锁定，回解锁页 |
| 10 分钟没有键鼠输入 | 自动锁定 |
| 收进托盘 | 立刻锁定，托盘图标提示图库状态 |
| 解锁密码输错 | 前 4 次不罚；之后 1、2、4、8… 秒翻倍，封顶 5 分钟 |
| 截图 / 录屏 / 屏幕共享 | `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`，窗口不出现在捕获内容里 |

## 目录布局

```
%APPDATA%/TuGuan/
├── keyring.json         # KEK 包裹的 DEK
├── local-key.bin        # 可选：DPAPI 包裹的 DEK（本机免密）
├── metadata.json        # 图库元数据（整体加密，锁定后连文件名都读不到）
├── images/<id>.img      # 原图密文
├── thumbs/<id>.jpg      # 缩略图密文（内容为 JPEG）
└── logs/tuguan.log      # 运行日志（超过 1 MiB 滚成 tuguan.log.1）
```

## 备份与换机

图库是自包含的：把整个 `%APPDATA%/TuGuan` 目录拷到另一台电脑，装上同一个程序、把目录放回同样位置（或用 `TUGUAN_HOME` 指过去），用**主密码**解锁即可继续用，不需要重新初始化，数据也不会丢。

| 带得走？ | 说明 |
|---|---|
| `keyring.json` + `images/` + `thumbs/` + `metadata.json` | 能。DEK 由主密码经 Argon2id(64 MiB, t=3) 派生后包裹，跟机器无关；换机后输密码就能解开 |
| `local-key.bin`（本机免密） | **不能**。DPAPI 密文绑定「这台机器 + 这个 Windows 账户」；换机后解不开，程序会自动删掉它并提示「本机凭据在这台电脑上解不开，已清除，请用主密码」 |
| 主密码 | 唯一的钥匙。**忘了就等于数据作废**，没有恢复码也没有后门 |

临时在别的电脑上用，可以设 `TUGUAN_HOME` 指到 U 盘里的图库目录；但别把密码和 U 盘放在一起，那等于把钥匙插在锁上。

## 构建与运行

```bash
cargo run --release --bin tuguan
```

需要 Rust 1.80+。Windows 上推荐 MSVC 工具链（CI 走这条）；GNU 工具链也能编译，但要额外满足一个条件，见下。

#### 用 GNU 工具链编译时

`rustup show` 显示 `x86_64-pc-windows-gnu` 时，`cargo build --release` 可能报：

```text
error: error calling dlltool 'dlltool.exe': program not found
error: could not compile `windows-threading` / `windows-result` / `getrandom`
```

`windows-*` 系列 crate 用 `raw-dylib` 链接系统 DLL，rustc 需要 `dlltool.exe` **在 PATH 上**才能生成导入库。rustup 自带的那份藏在 `<toolchain>/lib/rustlib/<target>/bin/self-contained/`，它只是个包装器，直接调会在 `CreateProcess` 处失败。

装一份 mingw-w64（WinLibs / MSYS2 都行），把它的 `bin` 目录加进 PATH 即可：

```powershell
$env:Path = "C:\path\to\mingw64\bin;$env:Path"   # 当前会话
cargo build --release --bin tuguan
```

改了用户级 PATH 后要**新开终端**才生效（环境变量是进程启动时的快照，旧会话不会自动更新）。同一份代码 GNU 产物约 15 MB、MSVC 约 7.5 MB，差别是静态链进来的运行库，功能一致。


程序链接成 Windows GUI 子系统（`main.rs` 顶部的 `#![cfg_attr(windows, windows_subsystem = "windows")]`），**双击 exe 不会弹出控制台黑窗口**。所以日志不走屏幕：从终端启动时同时输出到 `stderr`，另外始终追加到 `%APPDATA%/TuGuan/logs/tuguan.log`（默认只记 warn 及以上，不含图片内容和文件名）。想看详细过程就 `RUST_LOG=tuguan=info` 再启动（只放行图管自己的日志，第三方图形栈的 Vulkan 噪音默认已静音）；崩溃会弹一个原生提示框并指向这个日志文件。

跑测试（加密往返、导入读回、密文校验、锁定再解锁、DPAPI 封装、节流曲线、图标档位与缩放）：

```bash
cargo test --workspace
```

### 打 MSI 安装包

安装包定义在 `installer/tuguan.wxs`，用 WiX Toolset v3 的 `candle` / `light` 直接编译，不依赖 `cargo-wix`：

```powershell
cargo build --release --bin tuguan
candle -arch x64 -dVersion=0.1.0 installer\tuguan.wxs -o obj\
light  -o dist\tuguan-desktop.msi obj\tuguan.wixobj
```

装到 `%ProgramFiles%\TuGuan`，开始菜单和桌面各一个快捷方式，卸载会清干净；图库数据在 `%APPDATA%\TuGuan`，卸载不动它。

### 图标

桌面端图标和移动端是同一朵玫瑰：`crates/app/assets/icon-*.png` 由 `installer/make-icons.py` 从移动端自适应图标的前景图生成（黑底 + 移动端那朵花，补上启动器会裁出来的圆角），`installer/tuguan.ico` 用同一套参数。各尺寸是预渲染的——16/24/32 这类极小尺寸需要单独提亮锐化，否则花瓣暗部会和黑底糊成一团。改了图标样式就重跑脚本，把 PNG 和 ico 一起提交：

```powershell
python installer/make-icons.py <ic_launcher_foreground.png 路径>
```

CI 在 `.github/workflows/build.yml`：Windows 上 clippy + test + release 构建，产物是 `tuguan.exe` 和 `tuguan-desktop.msi`。

## 目录结构

```
crates/
├── core/    # 加密容器、密钥库、加密仓库（纯逻辑，可单测）
└── app/     # egui 界面、后台任务、查看器瓦片渲染、Win32 原生能力（托盘/DPAPI/防截屏）
             assets/  # 各尺寸图标，编译期嵌进二进制
installer/   # WiX 安装包定义、图标与图标生成脚本
```

`core` 不依赖任何 UI，也不碰平台 API，将来要出 CLI 或别的前端可以直接复用。

## 已知限制

- 只支持 `image` crate 能解的格式（JPEG / PNG / GIF / WebP / BMP / TIFF），HEIC 需要额外解码器。
- 导入是「移动」语义：导入成功后原文件会被删除，否则隐私无从谈起。
- 解码后在内存里是整张 RGBA，超大图（>100 MP）可能吃满内存。
- 只有 Windows 实现了托盘、DPAPI、防截屏；其他平台上这些能力静默缺席（界面照常）。
- 安装包没有代码签名，SmartScreen 会提示「未知发布者」。

## License

MIT
