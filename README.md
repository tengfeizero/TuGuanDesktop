# 图管 · 桌面端

把图片、音频、视频放进一个**连文件被拷走也打不开**的加密图库。手机端 [TuGuan](https://github.com/tengfeizero/TuGuan) 的桌面版本，同一套 `TG02` 加密容器。

> **当前状态**：主流程全部可用 —— 设置主密码 → 解锁 → 导入 → 列表 → 查看器 / 播放页（缩放 / 平移 / 瓦片渲染 · 音视频播放），
> 图库分类为「图片 / 音频 / 视频」三段底部悬浮菜单（进入默认图片），每个分类下可用**目录**归纳整理。
> 外加托盘常驻、空闲自动锁定、防截屏、本机免密（DPAPI）、修改主密码、密码错误节流、MSI 安装包。

## 为什么必须加密

桌面没有 Android 那种应用沙箱：文件就在磁盘上，任何一个程序、任何一个插上 U 盘的人都能读走。所以这里的加密不是「加固项」，而是**唯一防线**。

## 加密结构

```
主密码 ──Argon2id(64 MiB, t=3)──▶ KEK ──AES-GCM──▶ 包裹 32 字节 DEK
                                                      │
                                          DEK ──AES-256-GCM──▶ 每个媒体文件
```

### `TG02` 分块容器

写入一律走 `TG02`（旧版 `TG01` 整段 GCM 只读兼容，开发阶段不再写）：

```
24 字节明文头 = "TG02"(4B) + 块大小(4B, 大端) + 明文总长(8B) + nonce 前缀(8B)
每块 IV = nonce前缀(8B) ‖ 块号 u32 大端(4B)，块号 = 明文偏移 / blockSize
默认块 1 MiB（合法区间 4 KiB ..= 8 MiB）；明文上限 i32::MAX，与手机端一致
```

好处是**不需要索引表**：给定明文偏移就能算出该解哪一块。播放/查看时用 `BlockReader`（`Read + Seek` + 4 块 MRU 缓存）按需解密，磁盘上永远不落明文。手机端同一套格式，桌面写出的文件手机能直接读。

| 部件 | 位置 | 生命周期 |
|---|---|---|
| 主密码 | 只在你脑子里 | — |
| KEK | 内存 | 解锁期间 |
| DEK | `keyring.json` 里的密文 | 解锁期间在内存 |
| 媒体文件 | `images/<id>.img`，`TG02` 容器 | 一直是密文 |
| 本机凭据（可选） | `local-key.bin`，DPAPI 密文 | 一直存在，可随时撤销 |

改密码只需要用新 KEK 重新包裹那 32 字节 DEK，不必重加密整个图库。

锁定 = 把内存里的 DEK 逐字节清零（`zeroize`），并丢弃所有已解码的位图。

## 威胁模型

| 场景 | 结果 |
|---|---|
| 别的程序翻你的 `%APPDATA%` | ❌ 看到的是 `TG02` 密文 |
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

### 修改主密码

顶栏「设置 → 改密码」随时可改。改密码只做一件事：**用新密码派生新的 KEK，把那 32 字节 DEK 重新包一遍**——
图库文件一个字节都不动，再大的图库也是秒级完成。改完旧密码立即失效。

数据密钥没变，所以「本机免密」凭据仍然有效；不想要就先在解锁页取消勾选撤销它。忘了主密码同样没有后门，
改密码的前提是你还知道当前密码。

## 隐私行为

| 行为 | 说明 |
|---|---|
| 关闭窗口 | **收进托盘**，不退出。托盘菜单「退出」才真正结束 |
| 切到别的窗口 3 分钟 | 自动锁定，回解锁页 |
| 10 分钟没有键鼠输入 | 自动锁定 |
| 收进托盘 | 立刻锁定，托盘图标提示图库状态 |
| 正在播音频 / 视频时锁定、收托盘、切后台 | **立刻停止播放**（声音同步断，DEK 副本清零） |
| 解锁密码输错 | 前 4 次不罚；之后 1、2、4、8… 秒翻倍，封顶 5 分钟 |
| 修改主密码 | 需要先验证当前密码；只重新包裹 DEK，图库不重加密；对话框里的明文在关闭/锁定时清掉 |
| 截图 / 录屏 / 屏幕共享 | `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`，窗口不出现在捕获内容里；播放页就铺在同一个主窗口里，无独立子窗口 |

## 目录布局

```
%APPDATA%/TuGuan/
├── keyring.json         # KEK 包裹的 DEK
├── local-key.bin        # 可选：DPAPI 包裹的 DEK（本机免密）
├── metadata.json        # 图库元数据（文件夹 + 条目，整体加密，锁定后连文件名都读不到）
├── images/<id>.img      # 原图/音视频密文（TG02）
├── thumbs/<id>.jpg      # 缩略图密文（内容为 JPEG；音视频是封面 / 首帧）
└── logs/tuguan.log      # 运行日志（超过 1 MiB 滚成 tuguan.log.1）
```

## 音视频怎么播

播放页铺满整个主窗口（Esc 退出，底部进度条 + 上/下一），**没有独立播放窗口**，防截屏天然覆盖画面。

| 环节 | 做法 |
|---|---|
| 读密文 | `BlockReader`（分块解密，`Read + Seek`），明文不出内存、不落盘 |
| 视频画面 | Media Foundation：自定义 `IMFByteStream` → `SourceReader` → RGB32 → egui 纹理；缩放到 **960×540 内**（宽高取偶），够看清且 CPU 占用正常 |
| 视频 / 音频声音 | symphonia 解码 + rodio/cpal 输出；**只认音轨**，不会像默认取轨那样在 MP4 里认到 H.264 视频轨 |
| 时间轴 | 有音轨以音频时钟为准，无音轨用墙钟扣暂停 |
| 解不出音轨的视频 | 静音播画面，并在播放页明示「这个视频没有/没法解码音轨」 |
| 切后台 / 锁定 / 收托盘 | 播放器立刻 drop，声音同步停 |

支持边界（开发阶段）：

- **图片**：`image` crate 能解的（JPEG / PNG / GIF / WebP / BMP / TIFF）。
- **音频**：symphonia 特性覆盖的 MP3 / AAC / FLAC / WAV / OGG / Vorbis / ALAC / PCM。
- **视频**：Windows 上 MF 能解的（MP4/H.264、WMV 等）；画面走 MF，声音走 symphonia（MP4/M4A 里的 AAC 音轨可以）。AVI/WMV 等音轨 symphonia 解不了的，静音播视频。
- **不支持**：老版 `TG01` 整段容器在开发阶段不考虑迁移；手机端新写的 `TG02` 可直接读。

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

- 图片只支持 `image` crate 能解的格式（JPEG / PNG / GIF / WebP / BMP / TIFF），HEIC 需要额外解码器。
- 音频/视频支持边界见上一节「音视频怎么播」；解不出音轨的视频会静音播并在界面提示。
- 视频解码上限 **960×540**（等比缩小），是逐帧转 RGBA 上纹理的性能取舍，不是解码器上限。
- 导入是「移动」语义：导入成功后原文件会被删除，否则隐私无从谈起。解码失败的源文件会**保留**并进「未导入」列表。
- 解码后在内存里是整张 RGBA / 视频帧队列，超大图（>100 MP）或超长视频拖动时可能吃内存。
- 开发阶段不考虑旧版 `TG01` 文件迁移；写入一律 `TG02`，与手机端互通。
- 只有 Windows 实现了托盘、DPAPI、防截屏、MF 视频解码；其他平台上这些能力静默缺席（界面照常，视频会提示未实现）。
- 安装包没有代码签名，SmartScreen 会提示「未知发布者」。

## License

MIT
