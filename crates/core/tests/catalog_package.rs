//! A package made by the tools of the catalogue repository (Ferdinand99/Nimble-Newt-Extensions, `tools/catalog.mjs`) installs
//! through the same code as any package. That repository writes zip files itself (stored, with fixed times and permissions, so
//! the same sources always give the same bytes and SHA-256); this test keeps the two sides in agreement. The fixture is the
//! package of its first entry, `com.ferdinand99.sample-hello` 1.0.0, and the entry below is what the signed index says about it.

use nimble_core::catalog::{check_manifest, check_package, CatalogEntry};
use nimble_core::extensions::ExtensionStore;

const PACKAGE: &[u8] = include_bytes!("data/catalogue-sample.nnext");
const SHA256: &str = "227373c2910d963a0b5c2139a654fded0c6504055f954059087b06fe775b363a";

fn entry() -> CatalogEntry {
    serde_json::from_value(serde_json::json!({
        "id": "com.ferdinand99.sample-hello", "name": "Sample: Hello", "description": "x", "author": "Nimble Newt", "license": "MIT",
        "version": "1.0.0", "minAppVersion": "0.2.0", "permissions": ["editor.read", "ui"],
        "url": "https://raw.githubusercontent.com/Ferdinand99/Nimble-Newt-Extensions/catalog/extensions/com.ferdinand99.sample-hello/1.0.0/com.ferdinand99.sample-hello-1.0.0.nnext",
        "sha256": SHA256, "size": PACKAGE.len(),
    }))
    .unwrap()
}

#[test]
fn a_package_of_the_catalogue_tools_matches_its_entry_and_installs() {
    check_package(&entry(), PACKAGE).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("p.nnext");
    std::fs::write(&file, PACKAGE).unwrap();
    let store = ExtensionStore::new(dir.path().join("extensions"));
    let inspected = store.inspect(&file, "0.5.0").unwrap();
    check_manifest(&entry(), &inspected.manifest).unwrap();
    assert_eq!(inspected.manifest.name, "Sample: Hello");
    store
        .install_from_zip(&file, "0.5.0", false, Some(&inspected))
        .unwrap();
    let installed = store.get("com.ferdinand99.sample-hello").unwrap().unwrap();
    assert_eq!(installed.manifest.version, "1.0.0");
    // The script that was installed is the one in the package, and the installed folder passes the integrity check.
    let loaded = store.load("com.ferdinand99.sample-hello").unwrap();
    assert!(loaded.script.contains("selectionSize"));
}
