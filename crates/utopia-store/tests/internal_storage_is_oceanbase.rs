//! PostgreSQL is an external warehouse engine, never the application store.
use std::path::Path;

#[test]
fn postgres_driver_is_enabled_only_by_the_warehouse_host() {
    let workspace = include_str!("../../../Cargo.toml");
    let sqlx = workspace
        .split("sqlx = {")
        .nth(1)
        .expect("workspace sqlx dependency")
        .split("] }")
        .next()
        .unwrap();
    assert!(sqlx.contains("\"mysql\""));
    assert!(
        !sqlx.contains("\"postgres\""),
        "shared storage dependencies must not enable the PG driver"
    );
    let server = include_str!("../../utopia-server/Cargo.toml");
    assert!(server.contains("sqlx = { workspace = true, features = [\"postgres\"] }"));
}

#[test]
fn postgres_connections_are_confined_to_the_external_warehouse_engine() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    check_sources(crates);
}

fn check_sources(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check_sources(&path);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            // This is the sole allowed PG client, including its own warehouse tests.
            if path.ends_with("utopia-server/src/query_engine/postgres.rs")
                || path.ends_with("utopia-store/tests/internal_storage_is_oceanbase.rs")
            {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            for line in source
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
            {
                for forbidden in [
                    "sqlx::postgres",
                    "sqlx::Pg",
                    "PgPool",
                    "PgConnection",
                    "PgConnectOptions",
                    "sqlx::Postgres",
                ] {
                    assert!(
                        !line.contains(forbidden),
                        "{}: PG storage client outside the external warehouse engine: {line}",
                        path.display()
                    );
                }
            }
        }
    }
}
