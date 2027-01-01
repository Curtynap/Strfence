//! Freshness of the shared cross-language test-vector file.
//!
//! [`corpus::records`] derives every expected output from the public core API
//! and [`vectors::render`] serializes them in the file's exact form, so a
//! deliberate core behaviour change fails `golden_matches_core` until the
//! golden file is regenerated with
//! `STRFENCE_UPDATE_VECTORS=1 cargo test --test vectors -- --ignored`.

#[path = "support/corpus.rs"]
mod corpus;
#[path = "support/vectors.rs"]
mod vectors;

use std::ffi::OsStr;
use std::fs;

const GOLDEN: &str = include_str!("support/strfence-vectors.tsv");
const GOLDEN_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/strfence-vectors.tsv"
);

#[test]
fn golden_matches_core() {
    assert!(
        !GOLDEN.contains('\r'),
        "the golden file is pinned to LF newlines (.gitattributes)"
    );
    let rendered = vectors::render(&corpus::records());
    assert_eq!(
        rendered, GOLDEN,
        "the golden file is stale: run `STRFENCE_UPDATE_VECTORS=1 cargo test --test vectors -- --ignored` \
         after confirming that the core behaviour change is intended"
    );
}

#[test]
fn render_is_deterministic() {
    let once = vectors::render(&corpus::records());
    let twice = vectors::render(&corpus::records());
    assert_eq!(once, twice);
}

#[test]
fn parse_round_trips_render() {
    let records = corpus::records();
    assert_eq!(vectors::parse(&vectors::render(&records)), records);
    assert_eq!(vectors::parse(GOLDEN), records);
}

#[test]
#[ignore = "writes the golden file; opt in with STRFENCE_UPDATE_VECTORS=1"]
fn write_golden() {
    assert!(
        std::env::var_os("STRFENCE_UPDATE_VECTORS").as_deref() == Some(OsStr::new("1")),
        "refusing to write tests/support/strfence-vectors.tsv: \
         set STRFENCE_UPDATE_VECTORS=1 to regenerate the golden file"
    );
    fs::write(GOLDEN_PATH, vectors::render(&corpus::records())).expect("write the golden file");
}
