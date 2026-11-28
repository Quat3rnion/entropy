use serde::{Deserialize, Serialize};
use surrealdb::engine::local::{Db, Mem};
use surrealdb::types::{RecordId, SerdeWrapper};
use surrealdb::{Result, Surreal};
use tokio::sync::Barrier;

const SHARED: &str = "src/shared.rs";
const LEFT: &str = "src/left.rs";
const RIGHT: &str = "src/right.rs";

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Claim {
    owner: String,
    generation: i64,
}

fn claim_id(path: &str) -> RecordId {
    RecordId::new("claim", path)
}

async fn claim(
    db: &Surreal<Db>,
    path: &str,
    owner: &'static str,
    expected: i64,
) -> Result<Option<Claim>> {
    let mut result = db
        .query(
            "UPDATE $id SET owner = $owner, generation = $expected + 1 \
             WHERE generation = $expected RETURN owner, generation",
        )
        .bind(("id", claim_id(path)))
        .bind(("owner", owner))
        .bind(("expected", expected))
        .await?
        .check()?;
    let mut rows: Vec<SerdeWrapper<Claim>> = result.take(0)?;
    assert!(rows.len() <= 1, "one record ID must update at most one row");
    Ok(rows.pop().map(|row| row.0))
}

async fn read_claim(db: &Surreal<Db>, path: &str) -> Result<Claim> {
    let mut result = db
        .query("SELECT owner, generation FROM $id")
        .bind(("id", claim_id(path)))
        .await?
        .check()?;
    let mut rows: Vec<SerdeWrapper<Claim>> = result.take(0)?;
    assert_eq!(rows.len(), 1, "expected one claim record for {path}");
    Ok(rows.pop().unwrap().0)
}

async fn race(
    db: &Surreal<Db>,
    alice_path: &'static str,
    blair_path: &'static str,
) -> Result<(Option<Claim>, Option<Claim>)> {
    let start = std::sync::Arc::new(Barrier::new(2));
    let launch = |path, owner| {
        let db = db.clone();
        let start = start.clone();
        tokio::spawn(async move {
            start.wait().await;
            claim(&db, path, owner, 0).await
        })
    };
    let (alice, blair) = tokio::join!(launch(alice_path, "alice"), launch(blair_path, "blair"));
    Ok((alice.unwrap()?, blair.unwrap()?))
}

fn state(owner: &str, generation: i64) -> Claim {
    Claim {
        owner: owner.to_owned(),
        generation,
    }
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // The embedded engine overflowed the default Tokio stack in a dev build.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(16 * 1024 * 1024)
        .enable_all()
        .build()?
        .block_on(run())?;
    Ok(())
}

async fn run() -> Result<()> {
    let db = Surreal::new::<Mem>(()).await?;
    db.use_ns("trial").use_db("claims").await?;
    for path in [SHARED, LEFT, RIGHT] {
        db.query("CREATE $id SET owner = '', generation = 0")
            .bind(("id", claim_id(path)))
            .await?
            .check()?;
    }

    let (alice, blair) = race(&db, SHARED, SHARED).await?;
    let winner = match (alice, blair) {
        (Some(claim), None) => {
            assert_eq!(claim, state("alice", 1));
            claim
        }
        (None, Some(claim)) => {
            assert_eq!(claim, state("blair", 1));
            claim
        }
        results => panic!("same path: expected one success and one rejection, got {results:?}"),
    };
    println!("same path: one success; one rejection; generation=1");

    let (alice, blair) = race(&db, LEFT, RIGHT).await?;
    assert_eq!(alice, Some(state("alice", 1)));
    assert_eq!(blair, Some(state("blair", 1)));
    assert_eq!(read_claim(&db, LEFT).await?, state("alice", 1));
    assert_eq!(read_claim(&db, RIGHT).await?, state("blair", 1));
    println!("distinct paths: both succeeded; generation=1 on each");

    assert_eq!(claim(&db, SHARED, "casey", 0).await?, None);
    println!("stale generation: rejected expected=0");

    let fresh = read_claim(&db, SHARED).await?;
    assert_eq!(fresh, winner);
    assert_eq!(
        claim(&db, SHARED, "casey", fresh.generation).await?,
        Some(state("casey", 2))
    );
    let handed_off = read_claim(&db, SHARED).await?;
    assert_eq!(handed_off, state("casey", 2));
    println!(
        "handoff: fresh read generation={}; owner={}",
        handed_off.generation, handed_off.owner
    );
    Ok(())
}
