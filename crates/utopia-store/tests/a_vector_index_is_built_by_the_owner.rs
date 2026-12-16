//! 建索引要表的所有权（#1120）：运行身份是受限账号时，它自己建不出来，
//! 得用迁移那个身份的连接去建。
//!
//! 连库才测得到：建一个只有读写授权、不拥有任何表的登录账号，跟部署里的 `utopia_app`
//! 一个处境。环境不给建账号的权限时跳过并说明原因；账号和索引自建自拆。
use utopia_store::vector_index::{self, Target};

const ROLE: &str = "utopia_index_probe";
const PASSWORD: &str = "index-probe-only";
// 别的测试不用的维度，索引名不会撞
const DIMS: usize = 19;

/// 把连接串里的身份换成受限账号：`mysql://owner:pw@host/db` → `mysql://probe:pw@host/db`
fn as_restricted(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("a mysql URL");
    let host_and_path = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
    format!("{scheme}://{ROLE}:{PASSWORD}@{host_and_path}")
}

/// 建一个有 DML 授权、不拥有表的账号。`false` = 这个环境不让我们建账号（跳过）。
///
/// OB 上身份分离与 PG 同一套规矩：`CREATE INDEX` 要表的 `INDEX`/所有权，光有
/// SELECT/INSERT/UPDATE/DELETE 不够。很多开发实例只发了一个库账号，验证不了这条，
/// 那就明说跳过，而不是让测试红在一个「没资格测」的环境上。
async fn prepare_restricted(owner: &sqlx::MySqlPool) -> anyhow::Result<bool> {
    if let Err(e) = sqlx::query(&format!("DROP USER IF EXISTS '{ROLE}'@'%'"))
        .execute(owner)
        .await
    {
        eprintln!("跳过：这个库账号没有建账号的权限（{e}）");
        return Ok(false);
    }
    let db: String = sqlx::query_scalar("SELECT DATABASE()").fetch_one(owner).await?;
    sqlx::query(&format!("CREATE USER '{ROLE}'@'%' IDENTIFIED BY '{PASSWORD}'"))
        .execute(owner)
        .await?;
    sqlx::query(&format!(
        "GRANT SELECT, INSERT, UPDATE, DELETE ON `{db}`.* TO '{ROLE}'@'%'"
    ))
    .execute(owner)
    .await?;
    Ok(true)
}

#[tokio::test]
async fn a_restricted_role_cannot_build_and_the_owner_can() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let owner = utopia_store::test_db::options()
        .max_connections(2)
        .connect(&url)
        .await?;
    utopia_store::db::migrate_mysql(&owner).await?;
    if !prepare_restricted(&owner).await? {
        owner.close().await;
        return Ok(());
    }
    vector_index::drop(&owner, Target::NameVectors, DIMS).await?;

    let app = utopia_store::test_db::options()
        .max_connections(2)
        .connect(&as_restricted(&url))
        .await?;
    let run = async {
        // 身份没分开时的老路：受限账号自己建，库拒绝
        let refused = vector_index::build_as_owner(&app, None, Target::NameVectors, DIMS).await;
        assert!(
            refused.is_err(),
            "只读写授权的账号建不了索引：{refused:?}"
        );
        assert_eq!(
            vector_index::status(&owner, Target::NameVectors, DIMS).await?,
            None,
            "nothing was built"
        );

        // 给了 owner 的连接串：同一个任务建得出来，应用的池子仍是受限账号
        let built =
            vector_index::build_as_owner(&app, Some(&url), Target::NameVectors, DIMS).await?;
        assert!(built.created);
        assert_eq!(
            vector_index::status(&app, Target::NameVectors, DIMS).await?,
            Some(true),
            "the restricted role sees a valid index it can use"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    app.close().await;
    let _ = vector_index::drop(&owner, Target::NameVectors, DIMS).await;
    let _ = sqlx::query(&format!("DROP USER '{ROLE}'@'%'"))
        .execute(&owner)
        .await;
    owner.close().await;
    run
}