//! The rules for a manifest that the catalogue repository checks in CI (`tools/rules.mjs`) are the rules of this program
//! (`validate_manifest`, `check_text`). `data/catalogue-rules.json` holds cases, each with the answer this program gives; the
//! catalogue repository holds the same file and runs its validator over it, so a rule that is changed on one side only fails
//! on that side. Keep the two copies equal (copy the file).

use nimble_core::catalog::is_license_text;
use nimble_core::extensions::validate_manifest;

#[test]
fn every_case_gets_the_answer_of_the_program() {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("data/catalogue-rules.json")).unwrap();
    let app = v["appVersion"].as_str().unwrap();
    let mut wrong = Vec::new();
    for c in v["cases"].as_array().unwrap() {
        let got = validate_manifest(&c["manifest"].to_string(), app);
        if got.is_ok() != c["ok"].as_bool().unwrap() {
            wrong.push(format!(
                "{}: expected ok={}, got {:?}",
                c["name"],
                c["ok"],
                got.err()
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} cases differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(v["cases"].as_array().unwrap().len() > 150);
}

/// The form of a licence text is checked by this program on every index entry, and by the catalogue's validator before an
/// entry is published (on top of the SPDX list). The same cases, with the answer of this program.
#[test]
fn every_license_form_gets_the_answer_of_the_program() {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("data/catalogue-rules.json")).unwrap();
    let forms = v["licenseForms"].as_array().unwrap();
    let wrong: Vec<String> = forms
        .iter()
        .filter(|c| is_license_text(c["value"].as_str().unwrap()) != c["ok"].as_bool().unwrap())
        .map(|c| format!("{}: expected ok={}", c["name"], c["ok"]))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(forms.len() > 15);
}
