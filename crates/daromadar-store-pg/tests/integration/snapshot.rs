//! `migrate_from_empty_matches_snapshot` (spec 13 Tests, spec 11 §3.1): the catalogue dump of a freshly migrated
//! database against `testdata/schema.snapshot`. The test always writes the dump to
//! `concat!(env!("CARGO_TARGET_TMPDIR"), "/schema.snapshot.actual")` before it compares, so
//! `cargo xtask schema-snapshot` can copy it over the snapshot; no environment variable selects a write mode.
//! The fixture case of spec 11 Tests (a migration that changes a column fails the check until the snapshot is
//! regenerated) runs the same comparison on a database with one more migration.

use std::path::{Path, PathBuf};

use daromadar_store_pg::{EXPECTED_VERSION, MIGRATIONS, Migration, PgPool, migrate, migrate_with};

use crate::support::TestDb;

/// The catalogue query (`sql/snapshot.sql`).
const SNAPSHOT_SQL: &str = include_str!("../../sql/snapshot.sql");

/// Where the test writes the dump for `cargo xtask schema-snapshot` (spec 11 §3.1).
const ACTUAL: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/schema.snapshot.actual");

/// The committed snapshot.
fn snapshot_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/schema.snapshot")
}

/// The dump of schema `daromadar`: one line per catalogue row; a function's source lines follow it with a `    | `
/// prefix and without trailing blanks, so the file survives editors that strip them.
pub async fn dump(owner: &PgPool) -> String {
    let rows: Vec<(String, String)> = sqlx::query_as(SNAPSHOT_SQL)
        .fetch_all(owner)
        .await
        .expect("catalogue query");
    let mut out = String::from(
        "# daromadar schema snapshot (spec 13 Tests): regenerate with `cargo xtask schema-snapshot`\n",
    );
    for (_, line) in rows {
        let mut lines = line.lines();
        if let Some(first) = lines.next() {
            out.push_str(first.trim_end());
            out.push('\n');
        }
        for more in lines {
            let more = more.trim_end();
            if more.trim().is_empty() {
                continue;
            }
            out.push_str("    | ");
            out.push_str(more);
            out.push('\n');
        }
    }
    out
}

/// `Ok` when equal, else a short report of the first differing lines.
pub fn compare(actual: &str, expected: &str) -> Result<(), String> {
    if actual == expected {
        return Ok(());
    }
    let a: Vec<&str> = actual.lines().collect();
    let e: Vec<&str> = expected.lines().collect();
    let first = a
        .iter()
        .zip(&e)
        .position(|(x, y)| x != y)
        .unwrap_or(a.len().min(e.len()));
    let mut report = format!(
        "schema snapshot differs at line {} ({} lines now, {} in the snapshot):\n",
        first + 1,
        a.len(),
        e.len()
    );
    for i in first..(first + 5) {
        if let Some(line) = e.get(i) {
            report.push_str(&format!("- {line}\n"));
        }
        if let Some(line) = a.get(i) {
            report.push_str(&format!("+ {line}\n"));
        }
    }
    Err(report)
}

async fn migrated_dump(admin: &str, migrations: &[Migration]) -> String {
    let db = TestDb::create_empty(admin).await;
    let owner = db.owner().await;
    migrate_with(&owner, migrations).await.expect("migrate");
    let text = dump(&owner).await;
    owner.close().await;
    db.teardown().await;
    text
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migrate_from_empty_matches_snapshot() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create_empty(&admin).await;
    let owner = db.owner().await;
    migrate(&owner).await.expect("migrate");
    let actual = dump(&owner).await;
    owner.close().await;
    db.teardown().await;
    std::fs::create_dir_all(env!("CARGO_TARGET_TMPDIR")).expect("target tmp dir");
    std::fs::write(ACTUAL, &actual).expect("write schema.snapshot.actual");
    let expected = std::fs::read_to_string(snapshot_path()).unwrap_or_default();
    if let Err(report) = compare(&actual, &expected) {
        panic!(
            "{report}\nThe dump of this run is {ACTUAL}; run `cargo xtask schema-snapshot` to copy it over \
             testdata/schema.snapshot after reviewing the change."
        );
    }
}

/// Spec 11 Tests: after a migration changes a column, the check fails until the snapshot is regenerated, and passes
/// once the new dump is the snapshot. The dumps of this test go to a directory of their own, never to the file that
/// `cargo xtask schema-snapshot` copies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_check_fails_after_a_fixture_migration_until_regenerated() {
    let admin = crate::it_require_pg!();
    let fixture = Migration::embedded(
        EXPECTED_VERSION + 1,
        "fixture_widen_display_name",
        "ALTER TABLE daromadar.workspaces ALTER COLUMN display_name TYPE varchar(200);\n",
    );
    let mut with_fixture = MIGRATIONS.to_vec();
    with_fixture.push(fixture);
    let current = migrated_dump(&admin, MIGRATIONS).await;
    let changed = migrated_dump(&admin, &with_fixture).await;

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "schema-snapshot-fixture-{}",
        crate::support::system::pid()
    ));
    std::fs::create_dir_all(&dir).expect("fixture dir");
    let snapshot = dir.join("schema.snapshot");
    std::fs::write(&snapshot, &current).expect("write the fixture snapshot");

    let committed = std::fs::read_to_string(&snapshot).expect("read");
    let report = compare(&changed, &committed).expect_err("a changed column fails the check");
    assert!(
        report.contains("+   column display_name character varying(200) not null"),
        "{report}"
    );
    // Regenerate: the new dump becomes the snapshot, and the check passes.
    std::fs::write(&snapshot, &changed).expect("regenerate");
    let regenerated = std::fs::read_to_string(&snapshot).expect("read");
    assert_eq!(compare(&changed, &regenerated), Ok(()));
    std::fs::remove_dir_all(&dir).expect("clean up");
}
