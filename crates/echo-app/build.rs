//! 编译 `ui/screens/main.slint` 声明式桌面界面为 Rust 组件代码。

fn main() {
    println!("cargo:rerun-if-changed=ui");
    if let Err(err) = slint_build::compile("ui/screens/main.slint") {
        panic!("编译 ui/screens/main.slint 失败：{err}");
    }
}
