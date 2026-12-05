//! 开发用：往一个图库里灌图片，方便手动验收界面。
//!
//! ```bash
//! cargo run -p tg_core --example seed -- <root> <password> <img1> <img2> ...
//! ```
//!
//! 注意：和 App 一样是「移动」语义，导入成功后源文件会被删除。

use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().expect("缺少图库目录"));
    let password = args.next().expect("缺少主密码");
    let files: Vec<PathBuf> = args.map(PathBuf::from).collect();

    let mut repo = if tg_core::Repository::is_initialized(&root) {
        let mut r = tg_core::Repository::open(&root).expect("打开图库失败");
        r.unlock(&password).expect("解锁失败");
        r
    } else {
        tg_core::Repository::init(&root, &password).expect("初始化失败")
    };

    match repo.import(&files, |done, total, meta| {
        let name = meta.map(|m| m.name.clone()).unwrap_or_else(|| "失败".into());
        println!("[{done}/{total}] {name}");
    }) {
        Ok(out) => println!(
            "完成：导入 {}，删除原文件 {}，失败 {}",
            out.imported,
            out.deleted,
            out.failed.len()
        ),
        Err(e) => eprintln!("导入失败：{e}"),
    }

    for m in repo.list() {
        println!("{}  {}x{}  {}", m.id, m.width, m.height, m.name);
    }
}
