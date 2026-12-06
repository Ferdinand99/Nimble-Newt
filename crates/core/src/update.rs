//! Update decision logic. The Tauri updater plugin downloads and verifies the signature;
//! this module holds the parts worth testing without a webview: reading `latest.json`,
//! comparing versions and turning failures into messages a person can act on.

use semver::Version;
use serde::{Deserialize, Serialize};

pub const MANIFEST_URL: &str =
    "https://github.com/Ferdinand99/Nimble-Newt/releases/latest/download/latest.json";

#[derive(Debug, Deserialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    pub_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum UpdateDecision {
    UpToDate,
    Available {
        version: String,
        notes: String,
        date: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateErrorKind {
    Offline,
    InvalidSignature,
    NotConfigured,
    BadManifest,
    Other,
}

fn parse_version(s: &str) -> Result<Version, UpdateErrorKind> {
    Version::parse(s.trim().trim_start_matches('v')).map_err(|_| UpdateErrorKind::BadManifest)
}

/// True when `candidate` is strictly newer than `current` by SemVer precedence: pre-releases sort before releases,
/// and build metadata (`0.4.1+x`) is ignored, so it never makes a version newer than the same version without it.
/// (`Version`'s own ordering uses build metadata as a tie-breaker, which is not SemVer precedence.)
pub fn is_newer(current: &str, candidate: &str) -> Result<bool, UpdateErrorKind> {
    Ok(
        parse_version(candidate)?.cmp_precedence(&parse_version(current)?)
            == std::cmp::Ordering::Greater,
    )
}

/// Defence in depth for the start of an install: the update that was found must still be strictly newer than the
/// running version. `check_update` only keeps such an update and the `Update` object does not change afterwards, so
/// this should never refuse; it makes sure that a later change in how pending updates are kept cannot turn into a
/// downgrade or a reinstall.
pub fn require_newer(current: &str, candidate: &str) -> Result<(), &'static str> {
    match is_newer(current, candidate) {
        Ok(true) => Ok(()),
        Ok(false) => Err("the update is not newer than this version, so it was not installed"),
        Err(_) => Err("the update's version could not be read, so it was not installed"),
    }
}

/// Decides what to tell the user given the running version and the raw `latest.json`.
pub fn decide(current: &str, manifest_json: &str) -> Result<UpdateDecision, UpdateErrorKind> {
    let m: Manifest =
        serde_json::from_str(manifest_json).map_err(|_| UpdateErrorKind::BadManifest)?;
    if is_newer(current, &m.version)? {
        Ok(UpdateDecision::Available {
            version: parse_version(&m.version)?.to_string(),
            notes: m.notes,
            date: m.pub_date,
        })
    } else {
        Ok(UpdateDecision::UpToDate)
    }
}

/// True when the configured updater public key is still the placeholder (or empty),
/// meaning this build was made before the owner set up update signing.
pub fn is_placeholder_key(pubkey: &str) -> bool {
    let k = pubkey.trim();
    k.is_empty() || k.starts_with("REPLACE_WITH")
}

/// Maps an error message from the updater plugin or the network stack to a category.
pub fn classify_error(message: &str) -> UpdateErrorKind {
    let m = message.to_ascii_lowercase();
    // "signed for version": the signature names another version than `latest.json` announces (the updater plugin's
    // check of `requireSignedVersion`); to the user that is a signature that does not fit, so the update is refused.
    if m.contains("signature")
        || m.contains("minisign")
        || m.contains("public key")
        || m.contains("signed for version")
    {
        UpdateErrorKind::InvalidSignature
    } else if [
        "error sending request",
        "dns",
        "connect",
        "timed out",
        "timeout",
        "network",
        "offline",
        "unreachable",
    ]
    .iter()
    .any(|k| m.contains(k))
    {
        UpdateErrorKind::Offline
    } else if m.contains("json")
        || m.contains("manifest")
        || m.contains("semver")
        || m.contains("version")
    {
        UpdateErrorKind::BadManifest
    } else {
        UpdateErrorKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &str =
        r#"{"version":"v0.2.0","notes":"Fixes","pub_date":"2026-01-01T00:00:00Z","platforms":{}}"#;

    #[test]
    fn compares_versions_semantically() {
        assert!(is_newer("0.1.0", "0.2.0").unwrap());
        assert!(is_newer("0.9.0", "0.10.0").unwrap());
        assert!(is_newer("1.0.0-beta.1", "1.0.0").unwrap());
        assert!(!is_newer("1.0.0", "1.0.0-beta.1").unwrap());
        assert!(!is_newer("0.2.0", "0.2.0").unwrap());
        assert!(!is_newer("0.3.0", "0.2.9").unwrap());
        assert!(is_newer("0.1.0", "v0.1.1").unwrap());
    }

    #[test]
    fn new_update_is_reported_with_notes() {
        match decide("0.1.0", M).unwrap() {
            UpdateDecision::Available {
                version,
                notes,
                date,
            } => {
                assert_eq!(version, "0.2.0");
                assert_eq!(notes, "Fixes");
                assert!(date.is_some());
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn no_update_when_current_or_ahead() {
        assert_eq!(decide("0.2.0", M).unwrap(), UpdateDecision::UpToDate);
        assert_eq!(decide("0.3.0", M).unwrap(), UpdateDecision::UpToDate);
    }

    #[test]
    fn broken_manifest_is_an_error() {
        assert_eq!(decide("0.1.0", "<html>"), Err(UpdateErrorKind::BadManifest));
        assert_eq!(
            decide("0.1.0", r#"{"version":"abc"}"#),
            Err(UpdateErrorKind::BadManifest)
        );
        assert_eq!(decide("zzz", M), Err(UpdateErrorKind::BadManifest));
    }

    #[test]
    fn placeholder_key_is_detected() {
        assert!(is_placeholder_key(
            "REPLACE_WITH_PUBLIC_KEY_SEE_docs/updates.md"
        ));
        assert!(is_placeholder_key("  "));
        assert!(!is_placeholder_key(
            "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEFCQ0Q="
        ));
    }

    #[test]
    fn classifies_errors() {
        assert_eq!(
            classify_error("the update signature could not be verified"),
            UpdateErrorKind::InvalidSignature
        );
        assert_eq!(
            classify_error("Minisign error: invalid public key"),
            UpdateErrorKind::InvalidSignature
        );
        assert_eq!(
            classify_error("error sending request for url (https://github.com/...)"),
            UpdateErrorKind::Offline
        );
        assert_eq!(
            classify_error("dns error: failed to lookup address"),
            UpdateErrorKind::Offline
        );
        assert_eq!(
            classify_error("expected value at line 1 json"),
            UpdateErrorKind::BadManifest
        );
        assert_eq!(classify_error("disk full"), UpdateErrorKind::Other);
    }

    #[test]
    fn only_a_strictly_newer_version_may_be_installed() {
        assert!(require_newer("0.4.0", "0.4.1").is_ok());
        assert!(require_newer("0.4.1", "v0.5.0").is_ok());
        assert!(require_newer("1.0.0-beta.1", "1.0.0").is_ok());
        assert!(require_newer("0.4.1", "0.4.1").is_err()); // a reinstall
        assert!(require_newer("0.4.1", "0.4.1+build.1").is_err()); // the same version with build metadata
        assert!(require_newer("0.4.1+build.1", "0.4.1").is_err());
        assert!(require_newer("0.4.1+a", "0.4.1+b").is_err());
        assert!(require_newer("0.4.1", "0.4.2+build.1").is_ok());
        assert!(!is_newer("0.4.1", "0.4.1+x").unwrap());
        assert!(require_newer("0.4.1", "0.4.0").is_err()); // a downgrade
        assert!(require_newer("1.0.0", "1.0.0-rc.1").is_err());
        assert!(require_newer("0.4.1", "").is_err());
        assert!(require_newer("0.4.1", "not a version").is_err());
        assert!(require_newer("broken", "0.5.0").is_err());
    }

    #[test]
    fn a_signed_version_that_does_not_match_is_a_signature_problem() {
        // The two errors of the updater plugin's `requireSignedVersion` check.
        assert_eq!(
            classify_error("The update was signed for version 0.3.0 but the update endpoint announced version 9.0.0. The endpoint response may have been tampered with to force installing a different release."),
            UpdateErrorKind::InvalidSignature
        );
        assert_eq!(
            classify_error("The update signature does not specify the version it was signed for, which `requireSignedVersion` requires. Re-sign and re-publish this release, or disable `requireSignedVersion`."),
            UpdateErrorKind::InvalidSignature
        );
    }
}
