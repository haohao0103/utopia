//! #517 在 OB 上的形状：MySQL 模式没有 LISTEN/NOTIFY，`listen_for_jobs` 恒为 `None`
//! （[`jobs::JobListener`] 是个永不构造的空枚举），worker 的空闲等待只剩轮询那一臂。
//! 于是这里守的是**轮询兜底本身没坏**：等满间隔、以 `Polled` 结束，入队的行还在，
//! worker 醒来抢得到。原先「通知比轮询快」「通知不早于行」两条在 OB 上无从构造。
//!
//! 要对着一个没有别的进程往里写任务的库跑。

use sqlx::MySqlPool;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use utopia_store::jobs::{self, Wake};

/// 短轮询：测试只关心兜底那一臂等满了间隔，不必等真正的两秒。
const POLL: Duration = Duration::from_millis(300);
static SERIAL: Mutex<()> = Mutex::const_new(());

async fn connect() -> anyhow::Result<Option<MySqlPool>> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(None);
    };
    Ok(Some(utopia_store::test_db::pool(&url).await?))
}

async fn remove(pool: &MySqlPool, id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM jobs WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn ob_has_no_wake_up_listener() -> anyhow::Result<()> {
    let _serial = SERIAL.lock().await;
    let Some(pool) = connect().await? else {
        return Ok(());
    };
    assert!(
        jobs::listen_for_jobs(&pool).await.is_none(),
        "MySQL 模式没有 LISTEN/NOTIFY，唤醒监听必须不存在"
    );
    Ok(())
}

/// 入队之后空闲等待照样结束，且醒来时那行已经看得见——兜底不能把活丢了
#[tokio::test]
async fn a_queued_job_is_there_when_the_poll_ends() -> anyhow::Result<()> {
    let _serial = SERIAL.lock().await;
    let Some(pool) = connect().await? else {
        return Ok(());
    };

    let id = jobs::enqueue(&pool, "wake_test", serde_json::json!({})).await?;
    let wake = jobs::wait_for_work(None, POLL).await;
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE id = ?")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    remove(&pool, id).await?;

    assert_eq!(wake, Wake::Polled);
    assert_eq!(visible, 1, "轮询醒来时排队的行必须已经提交可见");
    Ok(())
}

#[tokio::test]
async fn the_poll_still_fires_without_a_notification() -> anyhow::Result<()> {
    let _serial = SERIAL.lock().await;
    let Some(_pool) = connect().await? else {
        return Ok(());
    };

    let started = Instant::now();
    let wake = jobs::wait_for_work(None, POLL).await;
    let waited = started.elapsed();

    assert_eq!(wake, Wake::Polled);
    assert!(
        waited >= POLL,
        "the poll arm returned after {waited:?}, before its {POLL:?}"
    );
    Ok(())
}