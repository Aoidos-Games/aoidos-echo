//! 编译 `ui/main.slint` 声明式桌面界面为 Rust 组件代码。

fn main() {
    println!("cargo:rerun-if-changed=ui/main.slint");
    if let Err(err) = slint_build::compile("ui/main.slint") {
        panic!("编译 ui/main.slint 失败：{err}");
    }
}
