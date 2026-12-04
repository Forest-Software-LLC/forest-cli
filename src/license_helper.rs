const LICENSE_CANDIDATES: [&str; 5] = [
    "LICENSE",
    "LICENSE.txt",
    "LICENSE.md",
    "COPYING",
    "COPYING.txt",
];

const MIT_LICENSE_TEXT: &str = r#"MIT License
Copyright (c) {YEAR} {HOLDER}
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED “AS IS”, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, 
INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. 
IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, 
WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, 
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
"#;

pub fn get_mit_license_text(copyright_holder: &str) -> String {
    MIT_LICENSE_TEXT
        .replace("{YEAR}", &chrono::Utc::now().format("%Y").to_string())
        .replace("{HOLDER}", copyright_holder)
}

/// Position of `name` in the license file candidates, case-insensitive.
/// Lower wins when a package has several.
pub fn license_file_rank(name: &str) -> Option<usize> {
    LICENSE_CANDIDATES.iter().position(|candidate| name.eq_ignore_ascii_case(candidate))
}

/// The package's license file, matched case-insensitively (`License.md`,
/// `license`) the way the gateway does, so a Linux publish finds the same
/// file Windows and macOS do. Candidate order breaks ties.
fn find_license_file(cwd: &std::path::Path) -> Option<std::path::PathBuf> {
    let files: Vec<std::path::PathBuf> = std::fs::read_dir(cwd)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().map_or(false, |t| t.is_file()))
        .map(|e| e.path())
        .collect();
    LICENSE_CANDIDATES.iter().find_map(|candidate| {
        files
            .iter()
            .find(|p| p.file_name().map_or(false, |n| n.to_string_lossy().eq_ignore_ascii_case(candidate)))
            .cloned()
    })
}

/// Contract normalization: lowercase + collapse every whitespace run to a
/// single space (the fingerprint phrases assume it - an MIT header split
/// across lines must still match "mit license").
fn normalize_license_text(text: &str) -> String {
    text.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Deterministic license-text identification via the shared contract's
/// ORDERED fingerprint table (shared/contracts/licenses.json): the first
/// rule whose `allOf` substrings are all present AND (`anyOf` absent or one
/// present) wins. Order is load-bearing - AGPL/LGPL texts contain "general
/// public license" too, so the specific rules come first. Same table, same
/// semantics as forest-backend and forest-trust-gateway.
fn infer_license(text: &str) -> Option<&'static str> {
    let norm = normalize_license_text(text);
    crate::contracts::licenses()
        .text_fingerprints
        .iter()
        .find(|f| {
            f.all_of.iter().all(|s| norm.contains(s.as_str()))
                && (f.any_of.is_empty() || f.any_of.iter().any(|s| norm.contains(s.as_str())))
        })
        .map(|f| f.id.as_str())
}


pub fn detect_license(cwd: &std::path::Path) -> Option<(String, bool)> {
    if let Some(license_path) = find_license_file(cwd) {
        if let Ok(text) = std::fs::read_to_string(&license_path) {
            if let Some(license) = infer_license(&text) {
                return Some((license.to_string(), true));
            } else {
                return Some((format!("SEE LICENSE IN {}", license_path.file_name().unwrap().to_string_lossy()), false));
            }
        }
    }
    None
}

/// License data the registry attached to a package version. The registry
/// rates every version at publish time (static classification for standard
/// SPDX ids, AI-assisted review for custom license files).
#[derive(Debug, Clone)]
pub struct LicenseInfo {
    /// "scope/name@version"
    pub label: String,
    pub license: String,
    /// safe | caution | unsafe | pending | unknown
    pub rating: String,
    pub caveats: Vec<String>,
}

impl LicenseInfo {
    /// Ratings that warrant surfacing to the user.
    pub fn is_flagged(&self) -> bool {
        matches!(self.rating.as_str(), "unsafe" | "caution")
    }
}

/// Extract the license rating from a registry version-info response.
pub fn extract_license_info(package_info: &serde_json::Value, pkg_label: &str) -> LicenseInfo {
    let rating = package_info
        .get("licenseRating")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let license = package_info
        .get("license")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let caveats = package_info
        .get("licenseCaveats")
        .and_then(serde_json::Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(serde_json::Value::as_str)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();

    LicenseInfo {
        label: pkg_label.to_string(),
        license: license.to_string(),
        rating: rating.to_string(),
        caveats,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn license_file_is_found_in_any_case() {
        let dir = std::env::temp_dir().join(format!("forest-license-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("LICENSE")).unwrap(); // a dir never counts
        assert_eq!(find_license_file(&dir), None);
        std::fs::write(dir.join("Copying"), "x").unwrap();
        std::fs::write(dir.join("License.md"), "x").unwrap();
        let found = find_license_file(&dir).unwrap();
        assert_eq!(found.file_name().unwrap(), "License.md", "candidate order breaks ties");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_rating_and_caveats_from_version_response() {
        let info = extract_license_info(
            &json!({
                "license": "GPL-3.0",
                "licenseRating": "unsafe",
                "licenseCaveats": ["Derivatives must be open-sourced.", "Patent clause applies."]
            }),
            "scope/pkg@1.2.3",
        );
        assert_eq!(info.license, "GPL-3.0");
        assert_eq!(info.rating, "unsafe");
        assert_eq!(info.caveats.len(), 2);
        assert!(info.is_flagged());
    }

    #[test]
    fn caution_rating_is_flagged() {
        let info = extract_license_info(
            &json!({ "license": "Apache-2.0", "licenseRating": "caution" }),
            "scope/pkg@2.0.0",
        );
        assert!(info.is_flagged());
        assert!(info.caveats.is_empty());
    }

    #[test]
    fn safe_pending_and_missing_ratings_are_not_flagged() {
        for rating in [json!("safe"), json!("pending"), json!("unknown"), Value::Null] {
            let info = extract_license_info(
                &json!({ "license": "MIT", "licenseRating": rating }),
                "scope/pkg@1.0.0",
            );
            assert!(!info.is_flagged(), "rating {:?} must not be flagged", info.rating);
        }
    }

    // ---- Shared-contract vectors (cross-language drift tripwire) -------------
    // These are the canonical vectors every consumer asserts; a submodule bump
    // that changes inference behavior fails here instead of drifting silently.

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LicenseVectors {
        rating_lookups: Vec<(String, String)>,
        inference: Vec<(String, Option<String>)>,
    }

    fn license_vectors() -> LicenseVectors {
        serde_json::from_str(include_str!("../shared/contracts/licenses.vectors.json"))
            .expect("licenses.vectors.json failed to parse")
    }

    #[test]
    fn contract_inference_vectors_all_pass() {
        for (text, expected) in license_vectors().inference {
            assert_eq!(
                infer_license(&text),
                expected.as_deref(),
                "inference mismatch for {:?}",
                &text[..text.len().min(60)]
            );
        }
    }

    #[test]
    fn contract_rating_ids_are_known_spdx() {
        // The CLI has no local rating function - ratings are registry-side -
        // so ratingLookups is asserted for id-membership only.
        for (id, _) in license_vectors().rating_lookups {
            if id == "NotARealLicense" {
                continue;
            }
            assert!(
                crate::contracts::licenses().spdx_licenses.contains(&id),
                "rating vector id {} missing from spdxLicenses",
                id
            );
        }
    }

    #[test]
    fn sanitize_spdx_canonicalizes_contract_ids() {
        assert_eq!(sanitize_spdx("mit"), "MIT");
        assert_eq!(sanitize_spdx("0bsd"), "0BSD");
        assert_eq!(sanitize_spdx("cc-by-sa-4.0"), "CC-BY-SA-4.0");
        assert_eq!(sanitize_spdx("Custom-Thing"), "Custom-Thing");
    }
}

pub fn sanitize_spdx(license: &str) -> &str {
    // Fix common mistakes such as lowercase, missing dashes, etc. The
    // allowed-id list comes from the shared contract (single source of truth
    // with the registry - includes 0BSD and CC-BY-SA-4.0 the old inline
    // list lacked).
    let l = license.trim().to_uppercase();
    for spdx in &crate::contracts::licenses().spdx_licenses {
        if l == spdx.to_uppercase() {
            return spdx;
        }
    }
    license
}