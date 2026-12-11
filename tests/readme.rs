//! README.md is the crate's documentation, `docs/crate.md`, without the lines rustdoc hides in its
//! examples, so GitHub and crates.io show the examples as docs.rs does while `cargo test` still
//! compiles each one.

#[test]
fn the_readme_is_the_crate_docs_without_their_hidden_lines() {
    let root = env!("CARGO_MANIFEST_DIR");
    let docs = std::fs::read_to_string(format!("{root}/docs/crate.md")).expect("docs/crate.md");
    let expected = without_hidden_lines(&docs);
    let readme = format!("{root}/README.md");
    if std::env::var_os("UPDATE_README").is_some() {
        std::fs::write(&readme, &expected).expect("README.md is writable");
    }
    assert!(
        std::fs::read_to_string(&readme).expect("README.md") == expected,
        "README.md isn't docs/crate.md without its hidden lines: edit docs/crate.md, then run `UPDATE_README=1 cargo test --test readme`"
    );
}

/// `text` without the lines rustdoc hides in Rust code blocks: `# ...` and a lone `#`.
fn without_hidden_lines(text: &str) -> String {
    let (mut code, mut rust) = (false, false);
    let mut kept = String::new();
    for line in text.lines() {
        if let Some(info) = line.strip_prefix("```") {
            rust = !code && (info.is_empty() || info.starts_with("rust"));
            code = !code;
        } else if rust {
            let trimmed = line.trim_start();
            if trimmed == "#" || trimmed.starts_with("# ") {
                continue;
            }
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}
