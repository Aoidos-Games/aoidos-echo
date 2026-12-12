//! 编译 `ui/screens/main.slint` 声明式桌面界面为 Rust 组件代码。

use std::{collections::HashMap, env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=ui");
    // Windows 的 Slint 后端在注册原生菜单时会关闭窗口透明合成。
    let platform = if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        "ui/screens/platform/macos.slint"
    } else {
        "ui/screens/platform/default.slint"
    };
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let config = slint_build::CompilerConfiguration::new().with_library_paths(HashMap::from([(
        "echo-platform".to_owned(),
        manifest.join(platform),
    )]));
    if let Err(err) = slint_build::compile_with_config("ui/screens/main.slint", config) {
        panic!("编译 ui/screens/main.slint 失败：{err}");
    }
}
