//! Roblox publish preflight: entry-point (root) resolution and naming
//! rules. Reached only through the `Platform` seam.

use anyhow::Result;
use dialoguer::{theme::ColorfulTheme, Input};
use serde_json::Value;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::message::warn;
use crate::mounts::Mount;
use crate::platform::Preflight;

/// Resolve the package's `root` (its init file): honor an explicit
/// forest.json value, auto-detect at the first or second directory level,
/// or prompt. Always writes `forest_json["root"]`; never aborts.
/// `interactive: false` (publish --yes / CI) turns the root-file prompt into
/// a hard error.
pub fn publish_preflight(cwd: &Path, forest_json: &mut Value, interactive: bool) -> Result<Preflight> {
    // Validate `packagesDir` first: it ships as registry metadata and
    // becomes a folder name in every consumer's tree.
    if let Some(value) = forest_json.get("packagesDir") {
        let Some(dir) = value.as_str() else {
            anyhow::bail!("Invalid packagesDir in forest.json: must be a string.");
        };
        if let Err(reason) = crate::mounts::validate_folder_name(dir) {
            anyhow::bail!("Invalid packagesDir in forest.json: {}", reason);
        }
    }

    // Roblox uses `.luau`, but `.lua` is still valid, so accept either.
    const INIT_FILES: [&str; 2] = ["init.luau", "init.lua"];

    // A declared root is never swapped for a guess: a stale one is an
    // error (or a prompt), not a different entry point published quietly.
    let declared_root = forest_json["root"].as_str().map(String::from);
    let mut init_lua_path = match &declared_root {
        Some(root) => cwd.join(root),
        None => cwd.join(INIT_FILES[0]),
    };
    if let Some(root) = declared_root.as_ref().filter(|_| !init_lua_path.exists()) {
        if !interactive {
            anyhow::bail!(
                "forest.json root \"{}\" doesn't exist. Point \"root\" at the package's root module.",
                root
            );
        }
        warn(&format!("forest.json root \"{}\" doesn't exist.", root));
    }
    if declared_root.is_none() && !init_lua_path.exists() {
        // Top level first, then one directory deep. Sorted, and more than
        // one nested candidate is ambiguous rather than whichever the
        // filesystem lists first.
        let mut found: Option<PathBuf> = INIT_FILES.iter().map(|c| cwd.join(c)).find(|p| p.exists());
        if found.is_none() {
            let mut dirs: Vec<PathBuf> = fs::read_dir(cwd)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            let nested: Vec<PathBuf> = dirs
                .iter()
                .filter_map(|dir| INIT_FILES.iter().map(|c| dir.join(c)).find(|p| p.exists()))
                .collect();
            match nested.as_slice() {
                [only] => found = Some(only.clone()),
                [] => {}
                many if !interactive => anyhow::bail!(
                    "Found several possible root modules ({}). Set \"root\" in forest.json to the right one.",
                    many.iter()
                        .map(|p| p.strip_prefix(cwd).unwrap_or(p).to_string_lossy().replace('\\', "/"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => {}
            }
        }
        if let Some(p) = found {
            init_lua_path = p;
        }
    }

    if !init_lua_path.exists() && !interactive {
        anyhow::bail!(
            "Couldn't find the root module (init.luau or init.lua). Set \"root\" in forest.json to its path, e.g. \"src/init.luau\"."
        );
    }
    // As written (declared or typed), for the error.
    let shown_root = if init_lua_path.exists() {
        declared_root.unwrap_or_else(|| init_lua_path.to_string_lossy().into_owned())
    } else {
        if declared_root.is_none() {
            warn("Failed to resolve root for init.luau/init.lua");
        }
        let cwd_owned = cwd.to_path_buf();
        let typed: String = Input::with_theme(&ColorfulTheme::default())
            .with_prompt("Root file (init.luau or init.lua) not found. Please provide the relative path to your root file. (e.g. src/init.luau)")
            .validate_with(move |input: &String| {
                let path = cwd_owned.join(input);
                if input.is_empty() {
                    Err(anyhow::anyhow!("Path cannot be empty"))
                } else if fs::metadata(&path).is_err() {
                    Err(anyhow::anyhow!("File does not exist at the provided path"))
                } else if package_root(&cwd_owned, &path).is_none() {
                    Err(anyhow::anyhow!("File is outside the package folder"))
                } else {
                    Ok(())
                }
            })
            .interact_text()?;
        init_lua_path = cwd.join(&typed);
        typed
    };

    let root = package_root(cwd, &init_lua_path).ok_or_else(|| outside_package(&shown_root))?;
    forest_json["root"] = Value::String(root);

    Ok(Preflight::Continue)
}

/// The root file at `path` as forest.json's `root`: relative to `cwd`, with
/// forward slashes, since a backslash root never prefix-matches on
/// extraction elsewhere (see extract.rs). None when it's outside `cwd`.
fn package_root(cwd: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(cwd).map(Path::to_path_buf).ok().or_else(|| {
        // Another spelling of the package folder: a symlink, drive letter case.
        Some(path.canonicalize().ok()?.strip_prefix(cwd.canonicalize().ok()?).ok()?.to_path_buf())
    })?;
    root_parts(&relative.to_string_lossy()).map(|parts| parts.join("/"))
}

/// A root's path segments. None for a root outside the package folder.
fn root_parts(root: &str) -> Option<Vec<String>> {
    let root = root.replace('\\', "/");
    Path::new(&root)
        .components()
        .filter(|component| *component != Component::CurDir)
        .map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

fn outside_package(root: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "forest.json root \"{}\" is outside the package folder. Move the root module inside the folder that holds forest.json and point \"root\" at it.",
        root.replace('\\', "/")
    )
}

/// A nested root's folder (`src/init.luau` -> `src`), all of the package
/// install extracts. None for a top-level root. A root outside the package
/// folder is an error.
pub fn content_dir(forest_json: &Value) -> Result<Option<String>> {
    let Some(root) = forest_json["root"].as_str() else {
        return Ok(None);
    };
    let mut parts = root_parts(root).ok_or_else(|| outside_package(root))?;
    parts.pop(); // the root file itself
    Ok((!parts.is_empty()).then(|| parts.join("/")))
}

/// Paths forced out of the publish tarball: when any mount declares
/// dependencies, every mount and the lockfile are install artifacts, not
/// package content; consumers regenerate the default mount from the
/// manifest, and packing them would ship resolved dependencies inside the
/// tarball. Mounts live wherever their paths put them (the default one
/// follows `root`, e.g. `src/Packages/`), and one may sit inside the root
/// dir, so every pattern is derived, not hardcoded.
pub fn publish_ignores(mounts: &[Mount]) -> Vec<String> {
    if mounts.iter().all(|m| m.deps.is_empty()) {
        return Vec::new();
    }
    let mut patterns: Vec<String> = mounts.iter().map(|m| format!("/{}/", m.path)).collect();
    patterns.push("/forest-lock.json".to_string());
    patterns
}

/// Roblox package-name rule: letter start, then letters/digits/`_`/`-`.
pub fn validate_package_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let starts_with_letter = chars.next().map_or(false, |c| c.is_ascii_alphabetic());
    if !starts_with_letter {
        return Err("Invalid package name. Names must start with a letter.".to_string());
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err("Invalid package name. Only letters, numbers, underscores, and hyphens are allowed.".to_string());
    }
    Ok(())
}

/// PascalCase a package name into a valid Luau identifier (hyphen segments
/// joined and capitalized: "nav-mesh" -> "NavMesh"). Shared by the hyphen
/// advisory and init's starter-module scaffold.
pub(crate) fn pascal_ident(name: &str) -> String {
    name.split('-')
        .map(|part| {
            let mut c = part.chars();
            match c.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// Hyphenated names can't be dot-indexed in Luau, so discourage without
/// rejecting.
pub fn name_advisory(name: &str) -> Option<String> {
    if !name.contains('-') {
        return None;
    }
    Some(format!(
        "warning: hyphenated package names can't be dot-indexed in Luau requires; consider PascalCase (e.g. \"{}\")",
        pascal_ident(name)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_rule_matches_the_historic_behavior() {
        assert!(validate_package_name("DataStream").is_ok());
        assert!(validate_package_name("nav-mesh").is_ok(), "hyphens are legal on Roblox");
        assert!(validate_package_name("x_1").is_ok());
        assert!(validate_package_name("1thing").is_err());
        assert!(validate_package_name("_lead").is_err(), "must start with a letter");
        assert!(validate_package_name("a.b").is_err());
    }

    #[test]
    fn content_dir_is_a_nested_roots_folder() {
        let dir = |root: &str| content_dir(&serde_json::json!({ "root": root }));
        assert_eq!(dir("src/init.luau").unwrap().as_deref(), Some("src"));
        assert_eq!(dir("lib/src/Main.luau").unwrap().as_deref(), Some("lib/src"));
        assert_eq!(dir("./src/init.luau").unwrap().as_deref(), Some("src"));
        assert_eq!(dir("lib\\src\\init.luau").unwrap().as_deref(), Some("lib/src"), "Windows-typed root");
        // A top-level root installs its whole archive: no narrowing.
        assert_eq!(dir("init.luau").unwrap(), None);
        assert_eq!(dir("./ProfileStore.luau").unwrap(), None);
        assert_eq!(content_dir(&serde_json::json!({})).unwrap(), None);
    }

    #[test]
    fn preflight_refuses_a_root_outside_the_package() {
        let base = std::env::temp_dir().join(format!("forest-preflight-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let pkg = base.join("pkg");
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        std::fs::create_dir_all(base.join("other")).unwrap();
        std::fs::write(pkg.join("src/init.luau"), "return {}").unwrap();
        std::fs::write(base.join("other/init.luau"), "return {}").unwrap();

        // The files exist, so interactive runs never reach the prompt.
        let absolute = base.join("other/init.luau").to_string_lossy().replace('\\', "/");
        for root in [absolute.as_str(), "../other/init.luau", "src/../../other/init.luau"] {
            for interactive in [false, true] {
                let mut manifest = serde_json::json!({ "root": root });
                let err = match publish_preflight(&pkg, &mut manifest, interactive) {
                    Err(e) => e.to_string(),
                    Ok(_) => panic!("{root} must be rejected (interactive: {interactive})"),
                };
                let headline = format!("forest.json root \"{root}\" is outside the package folder.");
                assert!(err.starts_with(&headline), "{err}");
            }
        }

        // Inside the package, any spelling is written back relative.
        let absolute_inside = pkg.join("src/init.luau").to_string_lossy().into_owned();
        let mut inside = vec![absolute_inside, "./src/init.luau".to_string()];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&pkg, base.join("alias")).unwrap();
            inside.push(base.join("alias/src/init.luau").to_string_lossy().into_owned());
        }
        for root in inside {
            let mut manifest = serde_json::json!({ "root": root });
            assert!(publish_preflight(&pkg, &mut manifest, false).is_ok(), "{root}");
            assert_eq!(manifest["root"], "src/init.luau", "{root}");
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn content_dir_refuses_a_root_outside_the_package() {
        for root in ["../shared/init.luau", "src/../../init.luau", "/abs/src/init.luau"] {
            let err = content_dir(&serde_json::json!({ "root": root })).unwrap_err().to_string();
            assert!(err.contains("outside the package folder"), "{root}: {err}");
        }
    }

    fn ignores(manifest: Value) -> Vec<String> {
        let mounts = crate::mounts::project_mounts(&manifest, crate::platform::Platform::Roblox).unwrap();
        publish_ignores(&mounts)
    }

    #[test]
    fn publish_ignores_pack_artifacts_only_when_deps_declared() {
        let with_deps = serde_json::json!({ "dependencies": { "a/roads": "^1.0.0" } });
        assert_eq!(
            ignores(with_deps),
            vec!["/Packages/".to_string(), "/forest-lock.json".to_string()]
        );

        let empty_deps = serde_json::json!({ "dependencies": {} });
        assert!(ignores(empty_deps).is_empty());
        assert!(ignores(serde_json::json!({})).is_empty());
    }

    #[test]
    fn publish_ignores_cover_every_mount() {
        // DevPackages sits inside the root dir, so without its own pattern
        // the tarball would ship every dev dependency.
        let manifest = serde_json::json!({
            "root": "src/init.luau",
            "dependencies": {},
            "mounts": {
                "src/DevPackages": { "dependencies": { "roblox/testez": "^0.4.0" } },
                "ServerPackages": {}
            }
        });
        assert_eq!(
            ignores(manifest),
            vec![
                "/src/Packages/".to_string(),
                "/ServerPackages/".to_string(),
                "/src/DevPackages/".to_string(),
                "/forest-lock.json".to_string(),
            ]
        );
    }

    #[test]
    fn publish_ignores_follow_the_root_mount() {
        // A nested root moves the mount inside the root dir; the exclusion
        // must move with it or the tarball ships every installed dependency.
        let nested = serde_json::json!({
            "dependencies": { "a/roads": "^1.0.0" },
            "root": "src/init.luau"
        });
        assert_eq!(
            ignores(nested),
            vec!["/src/Packages/".to_string(), "/forest-lock.json".to_string()]
        );

        let top_level = serde_json::json!({
            "dependencies": { "a/roads": "^1.0.0" },
            "root": "init.luau"
        });
        assert_eq!(
            ignores(top_level),
            vec!["/Packages/".to_string(), "/forest-lock.json".to_string()]
        );
    }

    #[test]
    fn publish_ignores_follow_a_renamed_container() {
        // A renamed container is still the install mount: it must be
        // force-excluded (via packages_base) or the tarball ships every
        // resolved dependency inside the package.
        let renamed = serde_json::json!({
            "dependencies": { "a/roads": "^1.0.0" },
            "packagesDir": "roblox_packages"
        });
        assert_eq!(
            ignores(renamed),
            vec!["/roblox_packages/".to_string(), "/forest-lock.json".to_string()]
        );

        let nested = serde_json::json!({
            "dependencies": { "a/roads": "^1.0.0" },
            "root": "src/init.luau",
            "packagesDir": "roblox_packages"
        });
        assert_eq!(
            ignores(nested),
            vec!["/src/roblox_packages/".to_string(), "/forest-lock.json".to_string()]
        );
    }

    #[test]
    fn preflight_rejects_a_bad_packages_dir_early() {
        let dir = std::env::temp_dir().join(format!("forest-preflight-pd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("init.luau"), "return {}").unwrap();

        for bad in [serde_json::json!(".."), serde_json::json!("CON"), serde_json::json!(7)] {
            let mut manifest = serde_json::json!({ "root": "init.luau", "packagesDir": bad });
            // Preflight doesn't derive Debug, so match instead of unwrap_err.
            let err = match publish_preflight(&dir, &mut manifest, false) {
                Err(e) => e.to_string(),
                Ok(_) => panic!("{:?} must be rejected", bad),
            };
            assert!(err.contains("packagesDir"), "{:?}: {}", bad, err);
        }

        // A valid rename and the absent default both pass.
        let mut ok = serde_json::json!({ "root": "init.luau", "packagesDir": "roblox_packages" });
        assert!(publish_preflight(&dir, &mut ok, false).is_ok());
        let mut absent = serde_json::json!({ "root": "init.luau" });
        assert!(publish_preflight(&dir, &mut absent, false).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preflight_without_prompts_errors_on_a_missing_root() {
        let dir = std::env::temp_dir().join(format!("forest-preflight-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut manifest = serde_json::json!({ "root": "src/init.luau" });
        let err = match publish_preflight(&dir, &mut manifest, false) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("a missing root must be an error without prompts"),
        };
        assert!(err.contains("\"root\""), "{}", err);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hyphen_advisory_suggests_pascal_case() {
        let note = name_advisory("nav-mesh-query").unwrap();
        assert!(note.contains("NavMeshQuery"), "{}", note);
        assert!(name_advisory("NavMesh").is_none());
    }
}
