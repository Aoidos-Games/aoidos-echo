//! 从已暂存的 SDK 和 Cargo 锁定来源汇集两种发行包共用的许可文本。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use aoidos_media::SdkTarget;
use yuki_xtask::Result;
use yuki_xtask::tools::sha256_file;

use super::{SDK_PACKAGES, copy_file, copy_tree};

pub(super) fn collect(root: &Path, destination: &Path, target: SdkTarget) -> Result {
    let sdk_root = destination.join("sdk");
    let licenses = destination.join("THIRD_PARTY_LICENSES");
    fs::create_dir_all(&licenses)?;
    copy_file(&root.join("LICENSE"), &destination.join("LICENSE"))?;
    copy_file(
        &root.join("LICENSE"),
        &licenses.join("aoidos-echo-GPL-3.0-only.txt"),
    )?;
    for package in SDK_PACKAGES {
        let source = sdk_root.join(format!("aoidos-sdk-{package}-{}", target.as_str()));
        for candidate in [source.join("LICENSE"), source.join("THIRD_PARTY_LICENSES")] {
            if candidate.is_dir() {
                copy_tree(&candidate, &licenses.join(format!("aoidos-sdk-{package}")))?;
            } else if candidate.is_file() {
                copy_file(
                    &candidate,
                    &licenses.join(format!("aoidos-sdk-{package}-LICENSE.txt")),
                )?;
            }
        }
    }
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".cargo")))
        .ok_or("cannot locate Cargo home for dependency license collection")?;
    collect_cargo(
        &root.join("Cargo.lock"),
        &cargo_home,
        &licenses.join("rust"),
    )
}

fn collect_cargo(lock: &Path, cargo_home: &Path, license_root: &Path) -> Result {
    let sources = cargo_home.join("registry/src");
    if !sources.is_dir() {
        return Err(format!(
            "Cargo registry source cache is missing: {}",
            sources.display()
        )
        .into());
    }
    let lock: toml::Value = toml::from_str(&fs::read_to_string(lock)?)?;
    let packages = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .ok_or("Cargo.lock has no package list")?;
    fs::create_dir_all(license_root)?;
    let mut registries = fs::read_dir(&sources)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    registries.sort_unstable();
    let mut has_registry_license = false;
    let mut registry_packages = BTreeSet::new();
    let mut git_repositories = BTreeSet::new();
    for package in packages {
        let Some(source) = package.get("source").and_then(toml::Value::as_str) else {
            continue;
        };
        if let Some(source) = source.strip_prefix("git+") {
            let (repo, commit) = source
                .split_once('#')
                .ok_or("git dependency has no locked commit")?;
            let repo = repo.split('?').next().unwrap_or(repo);
            let repo = repo
                .rsplit('/')
                .next()
                .unwrap_or(repo)
                .trim_end_matches(".git");
            git_repositories.insert((repo.to_owned(), commit.to_owned()));
            continue;
        }
        if !source.starts_with("registry+") {
            return Err(format!("无法收集此依赖来源的许可证：{source}").into());
        }
        let Some(name) = package.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        let Some(version) = package.get("version").and_then(toml::Value::as_str) else {
            continue;
        };
        let directory = format!("{name}-{version}");
        if !registry_packages.insert(directory.clone()) {
            return Err(format!("多个锁定来源共用 {directory}，无法合并许可证目录").into());
        }
        let Some(source) = registry_source(
            cargo_home,
            &registries,
            &directory,
            package.get("checksum").and_then(toml::Value::as_str),
        )?
        else {
            // 其他平台的依赖可能未在本机解包。
            continue;
        };
        let mut licenses = Vec::new();
        collect_license_files(&source, &mut licenses)?;
        licenses.sort_unstable();
        for license in licenses {
            let metadata = fs::metadata(&license)?;
            if metadata.len() == 0 || metadata.len() > 1_000_000 {
                continue;
            }
            let dest = license_root
                .join(&directory)
                .join(license.strip_prefix(&source)?);
            fs::create_dir_all(dest.parent().ok_or("invalid license destination")?)?;
            copy_file(&license, &dest)?;
            has_registry_license = true;
        }
    }
    for (repo, commit) in git_repositories {
        let checkout_root = cargo_home.join("git/checkouts");
        let mut found = None;
        for checkout in fs::read_dir(&checkout_root)? {
            let checkout = checkout?.path();
            if !checkout
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(&format!("{repo}-")))
            {
                continue;
            }
            for revision in fs::read_dir(&checkout)? {
                let revision = revision?;
                let candidate = revision.path().join("LICENSE");
                let directory = revision.file_name();
                let Some(short) = directory.to_str() else {
                    continue;
                };
                if short.len() >= 7 && commit.starts_with(short) && candidate.is_file() {
                    found = Some(candidate);
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let license = found.ok_or_else(|| {
            format!("missing checked-out git dependency license: {repo}@{commit}")
        })?;
        copy_file(
            &license,
            &license_root.join(format!("git-{repo}-{commit}-LICENSE")),
        )?;
    }
    if !has_registry_license {
        return Err("no Cargo dependency license texts were found in the registry cache".into());
    }
    Ok(())
}

fn registry_source(
    cargo_home: &Path,
    registries: &[PathBuf],
    directory: &str,
    checksum: Option<&str>,
) -> Result<Option<PathBuf>> {
    let mut candidates = registries
        .iter()
        .map(|registry| (registry, registry.join(directory)))
        .filter(|(_, path)| path.is_dir())
        .peekable();
    let Some(first) = candidates.next() else {
        return Ok(None);
    };
    if candidates.peek().is_none() {
        return Ok(Some(first.1));
    }
    // 多个注册表可能提供同名同版本的不同 crate，按锁文件核对对应缓存归档。
    for (registry, source) in std::iter::once(first).chain(candidates) {
        let archive = cargo_home
            .join("registry/cache")
            .join(registry.file_name().ok_or("缺少注册表目录名")?)
            .join(format!("{directory}.crate"));
        if let Some(expected) = checksum
            && archive.is_file()
            && sha256_file(&archive)? == expected
        {
            return Ok(Some(source));
        }
    }
    Err(format!("无法确认 {directory} 的注册表许可来源，请检查归档缓存与 Cargo.lock").into())
}

fn collect_license_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            if entry.file_name() != "target" {
                collect_license_files(&path, files)?;
            }
        } else if ty.is_file() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name == "license"
                || name.starts_with("license.")
                || name.starts_with("license-")
                || name == "copying"
                || name.starts_with("copying.")
                || name == "notice"
                || name.starts_with("notice.")
            {
                files.push(path);
            }
        }
    }
    Ok(())
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use yuki_xtask::tools::Staging;

    #[test]
    fn registry_collision_uses_the_locked_archive_or_fails_closed() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-registries")?;
        let root = temp.path();
        let registries = ["first", "second"].map(|id| root.join("registry/src").join(id));
        let archive = |id: &str| root.join("registry/cache").join(id).join("dep-1.crate");
        for (id, registry) in ["first", "second"].into_iter().zip(&registries) {
            fs::create_dir_all(registry.join("dep-1"))?;
            fs::create_dir_all(root.join("registry/cache").join(id))?;
            fs::write(archive(id), id)?;
        }
        let digest = sha256_file(&archive("second"))?;
        let select = || registry_source(root, &registries, "dep-1", Some(&digest));
        assert_eq!(select()?, Some(registries[1].join("dep-1")));
        fs::remove_file(archive("second"))?;
        let Err(error) = select() else {
            return Err("缺失目标归档时不应使用其他来源".into());
        };
        assert!(error.to_string().contains("dep-1"), "{error}");
        assert_eq!(registry_source(root, &registries, "missing", None)?, None);
        let local = registries[1].join("only-2");
        fs::create_dir(&local)?;
        assert_eq!(
            registry_source(root, &registries, "only-2", None)?,
            Some(local)
        );
        Ok(())
    }

    #[test]
    fn license_sources_do_not_mix_workspace_git_and_registry_packages() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-package-licenses")?;
        let root = temp.path();
        let registry = root.join("registry/src/local");
        let checkout = root.join("git/checkouts/kit-example/1234567");
        let lock = root.join("Cargo.lock");
        let out = root.join("out");
        for name in ["local", "git-crate", "dep"] {
            let source = registry.join(format!("{name}-1.0.0"));
            fs::create_dir_all(&source)?;
            fs::write(source.join("LICENSE"), name)?;
        }
        fs::create_dir_all(&checkout)?;
        fs::write(checkout.join("LICENSE"), "kit")?;
        let revision = "1234567890abcdef1234567890abcdef12345678";
        fs::write(
            &lock,
            format!(
                r#"
[[package]]
name = "local"
version = "1.0.0"
[[package]]
name = "git-crate"
version = "1.0.0"
source = "git+https://example.invalid/org/kit?rev={revision}#{revision}"
[[package]]
name = "dep"
version = "1.0.0"
source = "registry+https://example.invalid/registry"
"#
            ),
        )?;
        collect_cargo(&lock, root, &out)?;
        assert_eq!(fs::read(out.join("dep-1.0.0/LICENSE"))?, b"dep");
        assert_eq!(
            fs::read(out.join(format!("git-kit-{revision}-LICENSE")))?,
            b"kit"
        );
        assert_eq!(fs::read_dir(&out)?.count(), 2);
        let duplicate = root.join("duplicate.lock");
        let mut contents = fs::read_to_string(&lock)?;
        contents.push_str(
            r#"
[[package]]
name = "dep"
version = "1.0.0"
source = "registry+https://example.invalid/other"
"#,
        );
        fs::write(&duplicate, contents)?;
        let Err(error) = collect_cargo(&duplicate, root, &root.join("collision")) else {
            return Err("同名同版本的锁定依赖不可覆盖许可".into());
        };
        assert!(
            error.to_string().contains("多个锁定来源共用 dep-1.0.0"),
            "{error}"
        );
        fs::rename(checkout.join("LICENSE"), checkout.join("missing"))?;
        let unrelated = root.join("git/checkouts/kit-example/1");
        fs::create_dir(&unrelated)?;
        fs::write(unrelated.join("LICENSE"), "unrelated")?;
        let Err(error) = collect_cargo(&lock, root, &root.join("retry")) else {
            return Err("不能用同名注册表包掩盖缺失的 Git 许可".into());
        };
        assert!(
            error.to_string().contains(&format!("kit@{revision}")),
            "{error}"
        );
        Ok(())
    }
}
