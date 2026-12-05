#!/usr/bin/env python3
"""从移动端图标生成桌面端图标：crates/app/assets/icon-*.png 与 installer/tuguan.ico。

素材就是移动端自适应图标的前景图（`TuGuan/app/src/main/res/drawable-nodpi/
ic_launcher_foreground.png`，一朵玫瑰），叠在 `values/colors.xml` 里
`ic_launcher_background` 指定的黑色底上——两边是同一朵花，用户一眼能对上。

为什么不运行时缩放：16/24/32 这种极小尺寸下，玫瑰花瓣的暗部会和黑底糊成一团，
必须单独提亮 + 锐化才认得出。所以各尺寸在这里预渲染、编译期嵌进二进制；托盘、
标题栏、任务栏、Explorer、安装包全都用同一套像素。

用法：
    python installer/make-icons.py <ic_launcher_foreground.png 路径>

装了 Pillow 就行，没有别的依赖。改过参数记得重跑，并把生成的 PNG 和 ico 一起提交。
"""
import os
import sys

from PIL import Image, ImageDraw, ImageEnhance, ImageFilter

# 圆角占比：手机启动器会把这枚自适应图标裁成圆角/圆形，桌面端补上同样的弧度，
# 免得在浅色标题栏里像一块硬邦邦的黑标签。
RADIUS_RATIO = 0.18
# 前景图在自适应图标画布（108dp）里的安全区是中央 72dp，即 66.7%；玫瑰本身
# 占 61%，原样保留，屏幕上看起来和手机一致。
SUPERSAMPLE = 4
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]
PNG_SIZES = [16, 24, 32, 48, 64, 128]


def load_foreground(path):
    fg = Image.open(path).convert("RGBA")
    if fg.width != fg.height:
        raise SystemExit(f"前景图应为正方形，实际 {fg.size}")
    return fg


def tile(fg, size):
    """黑底圆角瓦片 + 玫瑰，超采样画圆角后缩到目标尺寸。"""
    s = size * SUPERSAMPLE
    mask = Image.new("L", (s, s), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [0, 0, s - 1, s - 1], radius=int(s * RADIUS_RATIO), fill=255
    )
    canvas = Image.new("RGBA", (s, s), (0, 0, 0, 255))
    canvas.alpha_composite(fg.resize((s, s), Image.LANCZOS))
    out = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    out.paste(canvas, (0, 0), mask)
    return out.resize((size, size), Image.LANCZOS)


def gamma(im, g):
    """只抬 RGB，不动 alpha（圆角那圈半透明像素不能被一起改）。"""
    lut = [min(255, int(255 * ((i / 255) ** g))) for i in range(256)]
    r, gg, b, a = im.split()
    return Image.merge("RGBA", (r.point(lut), gg.point(lut), b.point(lut), a))


def polish(im, size):
    """按尺寸分档做易读性处理；大尺寸保持原样。"""
    if size <= 32:
        im = gamma(im, 0.72)
        im = ImageEnhance.Contrast(im).enhance(1.20)
        im = ImageEnhance.Color(im).enhance(1.25)
        im = im.filter(ImageFilter.UnsharpMask(radius=0.9, percent=90, threshold=2))
    elif size <= 64:
        im = gamma(im, 0.90)
        im = ImageEnhance.Color(im).enhance(1.10)
        im = im.filter(ImageFilter.UnsharpMask(radius=1.0, percent=45, threshold=2))
    return im


def main():
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    fg = load_foreground(sys.argv[1])
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    assets = os.path.join(root, "crates", "app", "assets")
    os.makedirs(assets, exist_ok=True)

    for size in PNG_SIZES:
        path = os.path.join(assets, f"icon-{size}.png")
        polish(tile(fg, size), size).save(path, "PNG", optimize=True)
        print(f"{path}  {os.path.getsize(path)} bytes")

    frames = [polish(tile(fg, s), s).convert("RGBA") for s in ICO_SIZES]
    ico = os.path.join(root, "installer", "tuguan.ico")
    # PIL 用最后一帧的 save + append_images 拼多尺寸 ico（256 那帧内部按 PNG 压）
    frames[-1].save(
        ico, format="ICO", sizes=[(s, s) for s in ICO_SIZES], append_images=frames[:-1]
    )
    print(f"{ico}  {os.path.getsize(ico)} bytes")


if __name__ == "__main__":
    main()
