use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::str::FromStr;
use std::sync::mpsc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use sqlx::{mysql::MySqlConnectOptions, ConnectOptions, Connection, Executor, MySqlConnection};

const DUMP_SQL: &str = "SET FOREIGN_KEY_CHECKS=0;\n\
CREATE TABLE restored_marker (value INT);\n\
INSERT INTO restored_marker VALUES (1);\n\
SET FOREIGN_KEY_CHECKS=1;\n";

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn migration_count() -> usize {
    std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations"))
        .unwrap()
        .map(|entry| entry.expect("read migration directory entry"))
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "sql"))
        .count()
}

struct RestoreTest {
    root: tempfile::TempDir,
    admin_url: String,
    database: String,
    url: String,
}

impl RestoreTest {
    async fn new(with_data: bool) -> Option<Self> {
        let admin_url = utopia_store::test_db::url()?;
        let root = tempfile::tempdir().unwrap();
        let database = format!(
            "utopia_restore_{}_{}",
            std::process::id(),
            root.path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .replace('.', "")
        )
        .to_lowercase();
        let options = MySqlConnectOptions::from_str(&admin_url).unwrap();
        let mut admin = MySqlConnection::connect_with(&options).await.unwrap();
        // 只修改和删除本例新建的数据库，不触碰 guard 提供的数据库。
        // 账号没有建库权限（OB 上常见的业务账号只有既有库的 DML/DDL）时跳过，
        // 而不是让整组用例一起红——没有空库就没法隔离地测恢复。
        if let Err(error) = admin
            .execute(format!("CREATE DATABASE `{database}`").as_str())
            .await
        {
            eprintln!("跳过：账号无权建库（{error}）");
            return None;
        }
        let url = options.database(&database).to_url_lossy().to_string();
        let fixture = Self {
            root,
            admin_url,
            url,
            database,
        };
        std::fs::create_dir(fixture.source()).unwrap();
        fixture.set_dump(DUMP_SQL);
        if with_data {
            std::fs::create_dir_all(fixture.source().join("data/files")).unwrap();
            std::fs::write(fixture.source().join("data/files/new.bin"), b"new data").unwrap();
            std::fs::write(fixture.source().join("data/secret.key"), b"archive key").unwrap();
        }
        fixture.pack();
        Some(fixture)
    }

    fn source(&self) -> PathBuf {
        self.root.path().join("source")
    }
    fn target(&self) -> PathBuf {
        self.root.path().join("target")
    }
    fn archive(&self) -> PathBuf {
        self.root.path().join("backup.tar.gz")
    }
    fn pack(&self) {
        self.pack_as(&self.archive());
    }
    fn pack_as(&self, archive: &Path) {
        let status = Command::new("tar")
            .arg("-czf")
            .arg(archive)
            .arg("-C")
            .arg(self.source())
            .arg(".")
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn set_dump(&self, sql: &str) {
        std::fs::write(self.source().join("database.sql"), sql).unwrap();
        let mut manifest: serde_json::Value =
            match std::fs::read(self.source().join("manifest.json")) {
                Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
                Err(_) => serde_json::json!({
                    "schema_version": migration_count(),
                    "utopia_version": "0.1.0",
                    "created_at": "2026-10-25T00:00:00Z",
                    "components": {
                        "database": {"path": "database.sql", "format": "sql", "bytes": 0},
                        "data_dir": {"path": "data", "present": false, "secret_key": false}
                    },
                    "checksums": {}
                }),
            };
        manifest["components"]["database"]["path"] = "database.sql".into();
        manifest["components"]["database"]["format"] = "sql".into();
        manifest["components"]["database"]["bytes"] = sql.len().into();
        manifest["checksums"] = serde_json::json!({
            "database.sql": format!("sha256:{}", sha256_hex(sql.as_bytes()))
        });
        std::fs::write(
            self.source().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn edit_manifest(&self, edit: impl FnOnce(&mut serde_json::Value)) {
        let path = self.source().join("manifest.json");
        let mut manifest = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut manifest);
        std::fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }

    fn cli(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_utopia"));
        command
            .current_dir(self.root.path())
            .env("UTOPIA_DATABASE_URL", &self.url)
            .env("UTOPIA_MIGRATION_URL", &self.url)
            .env("UTOPIA_DATA_DIR", self.source().join("data"))
            .stdin(Stdio::null());
        command
    }

    fn command(&self, flags: &[&str]) -> Command {
        let mut command = self.cli();
        command
            .args(["restore", "--from"])
            .arg(self.archive())
            .arg("--target-data-dir")
            .arg(self.target())
            .args(flags);
        command
    }

    fn restore(&self, flags: &[&str]) -> Output {
        self.command(flags).output().unwrap()
    }
    fn awaiting_confirmation(&self) -> Child {
        let mut child = self
            .command(&[])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut prompt = Vec::new();
            let result = loop {
                let mut byte = [0];
                if let Err(error) = stderr.read_exact(&mut byte) {
                    break Err(error);
                }
                prompt.push(byte[0]);
                if prompt.ends_with(b"Continue? [y/N] ") {
                    break Ok(());
                }
            };
            // 超时后接收端会关闭，此时发送失败属于正常清理。
            let _ = sender.send((result, stderr, prompt));
        });
        let error = match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok((Ok(()), stderr, _)) => {
                reader.join().unwrap();
                child.stderr = Some(stderr);
                return child;
            }
            Ok((Err(error), _, prompt)) => {
                format!("{error}; stderr: {}", String::from_utf8_lossy(&prompt))
            }
            Err(error) => format!("confirmation wait failed: {error}"),
        };
        drop(receiver);
        let _ = child.kill();
        let status = child
            .wait()
            .expect("reap restore after confirmation failure");
        reader.join().unwrap();
        panic!("restore did not reach confirmation: {error}; child status: {status}");
    }
    fn old_data(&self) {
        std::fs::create_dir_all(self.target().join("files")).unwrap();
        std::fs::write(self.target().join("files/old.bin"), b"old data").unwrap();
        std::fs::write(self.target().join("secret.key"), b"old key").unwrap();
    }
    fn assert_old_data(&self) {
        assert_eq!(
            std::fs::read(self.target().join("files/old.bin")).unwrap(),
            b"old data"
        );
        assert_eq!(
            std::fs::read(self.target().join("secret.key")).unwrap(),
            b"old key"
        );
        assert!(!self.target().join("files/new.bin").exists());
    }
    async fn connection(&self) -> MySqlConnection {
        MySqlConnection::connect(&self.url).await.unwrap()
    }
}

impl Drop for RestoreTest {
    fn drop(&mut self) {
        let admin_url = self.admin_url.clone();
        let database = self.database.clone();
        let cleanup = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let mut admin = MySqlConnection::connect(&admin_url).await.unwrap();
                admin
                    .execute(format!("DROP DATABASE `{database}`").as_str())
                    .await
                    .unwrap();
            });
        })
        .join();
        if let Err(panic_payload) = cleanup {
            eprintln!("failed to clean up test database {}", self.database);
            // 清理失败时保留最初的测试错误，避免 Drop 中二次 panic 中止整个进程。
            if !std::thread::panicking() {
                std::panic::resume_unwind(panic_payload);
            }
        }
    }
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_failure(output: &Output, message: &str) {
    assert!(
        !output.status.success(),
        "unexpected success: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(message),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn object_count(connection: &mut MySqlConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE()) \
              + (SELECT COUNT(*) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE())",
    )
    .fetch_one(&mut *connection)
    .await
    .unwrap()
}

#[tokio::test]
async fn nonempty_directory_requires_force_before_database_restore() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    fixture.old_data();
    for flags in [vec!["--yes"], vec!["--yes", "--dry-run"]] {
        assert_failure(&fixture.restore(&flags), "--force");
        fixture.assert_old_data();
    }
}

#[tokio::test]
async fn database_changed_during_confirmation_is_rejected_before_restore() {
    let Some(fixture) = RestoreTest::new(false).await else {
        return;
    };
    let mut child = fixture.awaiting_confirmation();
    let mut connection = fixture.connection().await;
    connection
        .execute("CREATE TABLE confirmation_sentinel (value integer)")
        .await
        .unwrap();
    connection
        .execute("INSERT INTO confirmation_sentinel VALUES (99)")
        .await
        .unwrap();
    child.stdin.take().unwrap().write_all(b"y\n").unwrap();
    assert_failure(
        &child.wait_with_output().unwrap(),
        "target database is non-empty",
    );
    let unchanged: i32 = sqlx::query_scalar("SELECT value FROM confirmation_sentinel")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(unchanged, 99);
    assert!(!fixture.target().exists());
}

#[tokio::test]
async fn data_directory_changed_during_confirmation_is_rejected_before_restore() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    let mut child = fixture.awaiting_confirmation();
    fixture.old_data();
    child.stdin.take().unwrap().write_all(b"y\n").unwrap();
    assert_failure(&child.wait_with_output().unwrap(), "--force");
    fixture.assert_old_data();
}

#[tokio::test]
async fn force_replaces_old_files_and_key_instead_of_merging() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    fixture.old_data();
    assert_success(&fixture.restore(&["--yes", "--force", "--dry-run"]));
    fixture.assert_old_data();
    assert_success(&fixture.restore(&["--yes", "--force"]));
    assert!(!fixture.target().join("files/old.bin").exists());
    assert_eq!(
        std::fs::read(fixture.target().join("files/new.bin")).unwrap(),
        b"new data"
    );
    assert_eq!(
        std::fs::read(fixture.target().join("secret.key")).unwrap(),
        b"archive key"
    );
    let mut connection = fixture.connection().await;
    assert_eq!(object_count(&mut connection).await, 1);
}

#[tokio::test]
async fn empty_tables_and_other_user_objects_also_require_force() {
    for statement in [
        "CREATE TABLE restore_empty (value integer)",
        "CREATE VIEW restore_view AS SELECT 1 AS value",
        "CREATE FUNCTION restore_function() RETURNS integer DETERMINISTIC RETURN 1",
    ] {
        let Some(fixture) = RestoreTest::new(false).await else {
            return;
        };
        fixture.connection().await.execute(statement).await.unwrap();
        for flags in [vec!["--yes"], vec!["--yes", "--dry-run"]] {
            assert_failure(&fixture.restore(&flags), "--force");
        }
    }
}

#[tokio::test]
async fn missing_components_and_invalid_targets_fail_before_restore() {
    for case in [
        "missing-data",
        "missing-database",
        "database-dir",
        "data-file",
        "target-file",
        "parent-file",
    ] {
        let Some(fixture) = RestoreTest::new(true).await else {
            return;
        };
        match case {
            "missing-data" => std::fs::remove_dir_all(fixture.source().join("data")).unwrap(),
            "missing-database" | "database-dir" => {
                std::fs::remove_file(fixture.source().join("database.sql")).unwrap();
                if case == "database-dir" {
                    std::fs::create_dir(fixture.source().join("database.sql")).unwrap();
                }
                fixture.edit_manifest(|manifest| manifest["checksums"] = serde_json::json!({}));
            }
            "data-file" => {
                std::fs::remove_dir_all(fixture.source().join("data")).unwrap();
                std::fs::write(fixture.source().join("data"), b"not a directory").unwrap();
            }
            "target-file" => std::fs::write(fixture.target(), b"keep this file").unwrap(),
            "parent-file" => {
                std::fs::write(fixture.target(), b"keep this parent").unwrap();
            }
            _ => unreachable!(),
        }
        fixture.pack();
        for dry_run in [false, true] {
            let mut command = fixture.command(&["--yes", "--force"]);
            if case == "parent-file" {
                command
                    .arg("--target-data-dir")
                    .arg(fixture.target().join("nested"));
            }
            if dry_run {
                command.arg("--dry-run");
            }
            let output = command.output().unwrap();
            assert!(
                !output.status.success(),
                "{case} accepted (dry_run={dry_run})"
            );
            if fixture.target().is_file() {
                assert!(std::fs::read(fixture.target())
                    .unwrap()
                    .starts_with(b"keep this"));
            } else {
                assert!(!fixture.target().exists());
            }
        }
    }
}

#[tokio::test]
async fn unreplaceable_targets_fail_before_restore() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    let filesystem_root = fixture.root.path().ancestors().last().unwrap();
    for target in [Path::new("."), Path::new(".."), filesystem_root] {
        for dry_run in [false, true] {
            let mut command = fixture.command(&["--yes", "--force"]);
            command.arg("--target-data-dir").arg(target);
            if dry_run {
                command.arg("--dry-run");
            }
            assert_failure(&command.output().unwrap(), "replaceable directory");
            assert!(!fixture.target().exists());
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn dump_component_with_trailing_dot_or_slash_uses_its_normalized_file_path() {
    for dump in ["database.sql/", "database.sql/."] {
        let Some(fixture) = RestoreTest::new(false).await else {
            return;
        };
        fixture.edit_manifest(|manifest| manifest["components"]["database"]["path"] = dump.into());
        fixture.pack();
        assert_success(&fixture.restore(&["--yes", "--dry-run"]));
        assert_success(&fixture.restore(&["--yes"]));
        assert!(!fixture.target().exists());
        let mut connection = fixture.connection().await;
        assert_eq!(object_count(&mut connection).await, 1);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn missing_parent_followed_by_traversal_is_rejected_before_restore() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    fixture.old_data();
    let missing = fixture.root.path().join("missing");
    for flags in [vec!["--yes"], vec!["--yes", "--dry-run"]] {
        let output = fixture
            .command(&flags)
            .arg("--target-data-dir")
            .arg(missing.join("../target"))
            .output()
            .unwrap();
        assert_failure(&output, "target data dir");
        assert!(
            !missing.exists(),
            "preflight must not create missing parents"
        );
        fixture.assert_old_data();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn force_restores_through_parent_traversal_in_an_existing_target() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    fixture.old_data();
    let output = fixture
        .command(&["--yes", "--force"])
        .arg("--target-data-dir")
        .arg(fixture.target().join("../target"))
        .output()
        .unwrap();
    assert_success(&output);
    assert!(!fixture.target().join("files/old.bin").exists());
    assert_eq!(
        std::fs::read(fixture.target().join("files/new.bin")).unwrap(),
        b"new data"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_targets_with_trailing_dot_or_slash_fail_before_restore() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    fixture.old_data();
    std::os::unix::fs::symlink(fixture.target(), fixture.root.path().join("link")).unwrap();
    for suffix in ["link", "link/.", "link/"] {
        for dry_run in [false, true] {
            let mut command = fixture.command(&["--yes", "--force"]);
            command
                .arg("--target-data-dir")
                .arg(fixture.root.path().join(suffix));
            if dry_run {
                command.arg("--dry-run");
            }
            assert_failure(&command.output().unwrap(), "target data dir");
            fixture.assert_old_data();
        }
    }
}

#[tokio::test]
async fn archive_component_paths_must_stay_inside_the_archive() {
    for component in ["database", "data_dir"] {
        for absolute in [false, true] {
            let Some(fixture) = RestoreTest::new(true).await else {
                return;
            };
            let outside = if absolute {
                fixture.root.path().join("outside")
            } else {
                PathBuf::from("../outside")
            };
            fixture.edit_manifest(|manifest| {
                manifest["components"][component]["path"] =
                    outside.to_string_lossy().as_ref().into();
                manifest["checksums"] = serde_json::json!({});
            });
            fixture.pack();
            for flags in [
                vec!["--yes", "--force"],
                vec!["--yes", "--force", "--dry-run"],
            ] {
                assert_failure(&fixture.restore(&flags), "invalid archive component path");
                assert!(!fixture.target().exists());
            }
        }
    }
}

#[tokio::test]
async fn database_failure_preserves_the_entire_old_directory() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    fixture.old_data();
    fixture.set_dump("THIS IS NOT VALID SQL;\n");
    fixture.pack();
    let output = fixture.restore(&["--yes", "--force"]);
    assert_failure(&output, "database restore failed");
    fixture.assert_old_data();
}

#[tokio::test]
async fn empty_target_restores_normally() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    std::fs::create_dir(fixture.target()).unwrap();
    assert_success(&fixture.restore(&["--yes"]));
    assert_eq!(
        std::fs::read(fixture.target().join("files/new.bin")).unwrap(),
        b"new data"
    );
    let mut connection = fixture.connection().await;
    assert_eq!(object_count(&mut connection).await, 1);
}

#[tokio::test]
async fn database_only_backup_leaves_existing_data_untouched() {
    let Some(fixture) = RestoreTest::new(false).await else {
        return;
    };
    fixture.old_data();
    assert_success(&fixture.restore(&["--yes", "--dry-run"]));
    fixture.assert_old_data();
    assert_success(&fixture.restore(&["--yes"]));
    fixture.assert_old_data();

    let Some(fixture) = RestoreTest::new(false).await else {
        return;
    };
    std::fs::write(
        fixture.target(),
        b"a database-only restore ignores this file",
    )
    .unwrap();
    for flags in [vec!["--yes", "--dry-run"], vec!["--yes"]] {
        assert_success(&fixture.restore(&flags));
        assert_eq!(
            std::fs::read(fixture.target()).unwrap(),
            b"a database-only restore ignores this file"
        );
    }
}

#[tokio::test]
async fn real_backup_and_restore_require_force_and_preserve_files_on_sql_failure() {
    let Some(fixture) = RestoreTest::new(true).await else {
        return;
    };
    let mut connection = fixture.connection().await;
    connection
        .execute("CREATE TABLE restored (value integer)")
        .await
        .unwrap();
    connection
        .execute("INSERT INTO restored VALUES (7)")
        .await
        .unwrap();
    // 使用环境密钥的部署即使要求备份密钥，也可能没有磁盘 secret.key。
    std::fs::remove_file(fixture.source().join("data/secret.key")).unwrap();
    let backup = |archive: &Path| {
        fixture
            .cli()
            .args([
                "backup",
                "--include-data-dir",
                "--include-secret-key",
                "--output",
            ])
            .arg(archive)
            .env("UTOPIA_SECRET_KEY", "11".repeat(32))
            .output()
            .unwrap()
    };
    let restore = |archive: &Path, target: &Path, flags: &[&str]| {
        fixture
            .cli()
            .args(["restore", "--from"])
            .arg(archive)
            .arg("--target-data-dir")
            .arg(target)
            .args(flags)
            .output()
            .unwrap()
    };
    let archive = fixture.root.path().join("real-backup.tar.gz");
    assert_success(&backup(&archive));
    connection.execute("DROP TABLE restored").await.unwrap();
    assert_success(&restore(
        &archive,
        &fixture.target(),
        &["--yes", "--dry-run"],
    ));
    assert_eq!(object_count(&mut connection).await, 0);
    assert!(!fixture.target().exists());
    assert_success(&restore(&archive, &fixture.target(), &["--yes"]));
    let restored: i32 = sqlx::query_scalar("SELECT value FROM restored")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(restored, 7);
    assert_eq!(
        std::fs::read(fixture.target().join("files/new.bin")).unwrap(),
        b"new data"
    );
    assert!(!fixture.target().join("secret.key").exists());

    connection
        .execute("UPDATE restored SET value = 99")
        .await
        .unwrap();
    let unused_target = fixture.root.path().join("database-guard-target");
    for flags in [vec![], vec!["--yes"], vec!["--yes", "--dry-run"]] {
        assert_failure(
            &restore(&archive, &unused_target, &flags),
            "target database is non-empty",
        );
        let unchanged: i32 = sqlx::query_scalar("SELECT value FROM restored")
            .fetch_one(&mut connection)
            .await
            .unwrap();
        assert_eq!(unchanged, 99);
        assert!(!unused_target.exists());
    }
    fixture.old_data();
    assert_success(&restore(&archive, &fixture.target(), &["--yes", "--force"]));
    let restored: i32 = sqlx::query_scalar("SELECT value FROM restored")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(restored, 7);
    assert!(!fixture.target().join("files/old.bin").exists());
    assert!(!fixture.target().join("secret.key").exists());

    // 备份文件里的 SQL 有错时，恢复必须报错且不替换旧数据目录。
    fixture.old_data();
    fixture.set_dump("THIS IS NOT VALID SQL;\n");
    fixture.pack();
    let failed = restore(&archive, &fixture.target(), &["--yes", "--force"]);
    assert_failure(&failed, "database restore failed");
    fixture.assert_old_data();
}