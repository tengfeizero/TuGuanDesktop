# 图管 · 桌面端

把图片放进一个**连文件被拷走也打不开**的加密图库。手机端 [TuGuan](https://github.com/tengfeizero/TuGuan) 的桌面版本，同一套 `TG01` 加密容器。

> **当前状态**：第 1 步骨架已跑通 —— 设置主密码 → 解锁 → 导入 → 列表 → 查看器（缩放 / 平移 / 瓦片渲染）。
> 托盘、空闲锁定策略、防截屏、安装包留到后续阶段。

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

改密码只需要用新 KEK 重新包裹那 32 字节 DEK，不必重加密整个图库。

锁定 = 把内存里的 DEK 逐字节清零（`zeroize`），并丢弃所有已解码的位图。

## 威胁模型

| 场景 | 结果 |
|---|---|
| 别的程序翻你的 `%APPDATA%` | ❌ 看到的是 `TG01` 密文 |
| 电脑丢了，硬盘被拆下来读 | ❌ 没有主密码解不开 |
| 攻击者拿到全部文件 + `keyring.json` | ❌ 需要爆破主密码，Argon2id 单次 64 MiB |
| 程序运行中被调试/内存 dump | ⚠️ 能拿到 DEK —— 任何本地加密都挡不住这个 |
| 你自己忘记主密码 | ❌ 图片永久无法恢复，没有后门 |

最后一条是设计选择，不是缺陷：能恢复的密钥，别人也能恢复。

## 目录布局

```
%APPDATA%/TuGuan/
├── keyring.json         # KEK 包裹的 DEK
├── metadata.json        # 图库元数据（整体加密，锁定后连文件名都读不到）
├── images/<id>.img      # 原图密文
└── thumbs/<id>.jpg      # 缩略图密文（内容为 JPEG）
```

## 构建与运行

```bash
cargo run --release --bin tuguan
```

需要 Rust 1.80+。Windows 上推荐 MSVC 工具链；GNU 工具链也能编译。

跑核心测试（加密往返、导入读回、密文校验）：

```bash
cargo test -p tg_core
```

CI 在 `.github/workflows/build.yml`：Windows 上 clippy + test + release 构建，产物 `tuguan.exe`。

## 目录结构

```
crates/
├── core/    # 加密容器、密钥库、加密仓库（纯逻辑，可单测）
└── app/     # egui 界面、后台任务、查看器瓦片渲染
```

`core` 不依赖任何 UI，将来要出 CLI 或别的前端可以直接复用。

## 已知限制

- 只支持 `image` crate 能解的格式（JPEG / PNG / GIF / WebP / BMP / TIFF），HEIC 需要额外解码器。
- 导入是「移动」语义：导入成功后原文件会被删除，否则隐私无从谈起。
- 解码后在内存里是整张 RGBA，超大图（>100 MP）可能吃满内存。
- 还没做安装包与代码签名。

## License

MIT
