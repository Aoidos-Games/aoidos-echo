//! 只对支持 Miri 的库运行测试，工具链和夹具模式由 Kit 控制。

use yuki_xtask::Result;
use yuki_xtask::diagnostics::{MiriHome, MiriMode, MiriSpec};
use yuki_xtask::paths::Project;
use yuki_xtask::provision::Tool;

use crate::policy::CI_POLICY;

pub(super) fn provision(project: &Project, args: &[String]) -> Result {
    match args {
        [tool] if tool == "--miri" => MiriHome::Isolated.prepare(project),
        [tool, info] if tool == "--miri" && info == "--cache-info" => {
            let cache = Tool::Miri(MiriHome::Isolated)
                .cache(project)?
                .ok_or("缺少 Miri 独立缓存")?;
            let path = cache.directory.strip_prefix(project.root())?;
            println!("key={}\npath={}", cache.key, path.display());
            Ok(())
        }
        _ => Err("用法：cargo provision --miri [--cache-info]".into()),
    }
}

pub(super) fn run(project: &Project, args: &[String]) -> Result {
    let mut home = MiriHome::Shared;
    let mut mode = MiriMode::Full;
    let mut packages = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--isolated" if home == MiriHome::Shared => home = MiriHome::Isolated,
            "--quick" if mode == MiriMode::Full => mode = MiriMode::Quick,
            option if packages.is_empty() => {
                let selected = option
                    .strip_prefix("--packages=")
                    .ok_or_else(|| format!("未知或重复的 ub-check 参数：{arg}"))?;
                for name in selected.split(',') {
                    if !CI_POLICY.miri_packages.contains(&name) || packages.contains(&name) {
                        return Err(format!("无效或重复的 Miri 包：{name:?}").into());
                    }
                    packages.push(name);
                }
            }
            _ => return Err(format!("未知或重复的 ub-check 参数：{arg}").into()),
        }
    }
    let spec = MiriSpec {
        lib_packages: if packages.is_empty() {
            CI_POLICY.miri_packages
        } else {
            &packages
        },
        bin_targets: &[],
    };
    home.run(project, mode, &spec)
}
