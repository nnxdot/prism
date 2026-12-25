//! Conservative, offline test selection. Paths enter an actual shell command
//! only after validation on both Windows and Unix. Empty means "ask the model".
use super::{Value, work::checked_path};
use std::{collections::BTreeSet, path::Path};

fn safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 384
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
        && !name.starts_with('/')
        && !name.split('/').any(|p| p == ".." || p.is_empty())
}

fn pick(root: &Path, file: &str) -> Option<String> {
    if !safe(file) || !checked_path(root, file).ok()?.is_file() {
        return None;
    }
    let path = Path::new(file);
    let dir = path.parent()?;
    let ext = path.extension()?.to_str()?;
    let name = path.file_stem()?.to_str()?;
    let exists = |p: &Path| {
        p.to_str().is_some_and(|s| {
            safe(&s.replace(std::path::MAIN_SEPARATOR, "/")) && checked_path(root, s).is_ok_and(|p| p.is_file())
        })
    };
    let nearest = |manifest: &str| dir.ancestors().find(|d| exists(&d.join(manifest)));
    let prefix =
        |d: &Path| if d.as_os_str().is_empty() { String::new() } else { format!("cd ./{} && ", d.to_str().unwrap()) };
    match ext {
        "rs" => {
            let package = nearest("Cargo.toml")?;
            let test = package.join("tests").join(format!("{name}.rs"));
            let focus = if exists(&test) && !name.starts_with('-') { format!(" --test {name}") } else { String::new() };
            Some(format!("{}cargo test{focus}", prefix(package)))
        }
        "go" => Some(format!("{}go test .", prefix(dir))),
        "swift" => Some(format!("{}swift test", prefix(nearest("Package.swift")?))),
        "java" => {
            if let Some(package) = nearest("pom.xml") {
                return Some(format!("{}mvn test", prefix(package)));
            }
            let package = nearest("build.gradle").or_else(|| nearest("build.gradle.kts"))?;
            Some(format!("{}gradle test", prefix(package)))
        }
        "c" | "cc" | "cpp" | "cxx" | "hpp" | "h" | "hh" | "hxx" => {
            let package = nearest("CMakeLists.txt")?;
            exists(&package.join("build/CTestTestfile.cmake"))
                .then(|| format!("{}ctest --test-dir build --output-on-failure --no-tests=error", prefix(package)))
        }
        "py" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "svelte" | "vue" => {
            let py = ext == "py";
            let package = if py {
                dir.ancestors()
                    .find(|d| {
                        ["pyproject.toml", "pytest.ini", "setup.cfg", "setup.py"].iter().any(|m| exists(&d.join(m)))
                    })
                    .unwrap_or(Path::new(""))
            } else {
                nearest("package.json").unwrap_or(Path::new(""))
            };
            let mut names = vec![];
            if py {
                let stem = name.strip_prefix("test_").or_else(|| name.strip_suffix("_test")).unwrap_or(name);
                names.extend([format!("test_{stem}.py"), format!("{stem}_test.py")]);
            } else {
                let stem = name.strip_suffix(".test").or_else(|| name.strip_suffix(".spec")).unwrap_or(name);
                for suffix in [ext, "ts", "js"] {
                    names.extend([format!("{stem}.test.{suffix}"), format!("{stem}.spec.{suffix}")]);
                }
            }
            let dirs =
                [dir.to_owned(), dir.join("__tests__"), dir.join("tests"), package.join("tests"), package.join("test")];
            let test = dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| exists(p))?;
            let rel = test.strip_prefix(package).ok()?.to_str()?;
            if py {
                return Some(format!("{}python -m pytest -q ./{rel}", prefix(package)));
            }
            let manifest = checked_path(root, package.join("package.json").to_str()?).ok()?;
            if manifest.is_file() && manifest.metadata().ok()?.len() < 512000 {
                let package_json: Value = serde_json::from_slice(&std::fs::read(manifest).ok()?).ok()?;
                let test_cmd = package_json["scripts"]["test"].as_str()?;
                if test_cmd.contains("vitest") || test_cmd.contains("jest") || test_cmd.contains("node --test") {
                    return Some(format!("{}npm test -- ./{rel}", prefix(package)));
                }
                return None;
            }
            matches!(ext, "js" | "cjs" | "mjs").then(|| format!("node --test ./{}", test.to_str().unwrap()))
        }
        _ => None,
    }
}

pub(super) fn select(root: &Path, files: &[Value]) -> Option<String> {
    if files.is_empty() || files.len() > 12 {
        return None;
    }
    let base = root.canonicalize().ok()?;
    let mut commands = BTreeSet::new();
    for file in files {
        commands.insert(pick(&base, &file.as_str()?.replace(std::path::MAIN_SEPARATOR, "/"))?);
    }
    // Multiple packages must not inherit another command's current directory.
    if commands.len() > 4 {
        return None;
    }
    if commands.len() == 1 {
        return commands.into_iter().next();
    }
    #[cfg(windows)]
    return None;
    #[cfg(not(windows))]
    Some(commands.into_iter().map(|s| format!("({s})")).collect::<Vec<_>>().join(" && "))
}
