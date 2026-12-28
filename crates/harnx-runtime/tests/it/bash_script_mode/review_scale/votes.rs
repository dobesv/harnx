//! Judges add later votes ahead of the ones they already published.
//!
//! These checks cover the records in `review-records.md`: which vote is
//! current, and what a reader sees while a batch is half written. Refusing a
//! mismatched `rev` and routing referrals are up to the agents.
use super::{Worker, PAGE_BUDGET};
use anyhow::{ensure, Context, Result};
use futures_util::future::try_join_all;
use serde_json::{json, Value};

/// Findings whose owners correct them after the first batch of votes. Enough
/// that the new votes need more than one page.
const REPAIRED: usize = 100;
/// A finding that isn't repaired but gets a second vote on the same revision.
const REVOTED: usize = 500;

struct Batch {
    votes: Vec<Value>,
    referrals: Vec<Value>,
}

/// Repair some findings, then have each Judge add two more batches to the
/// `first` votes it already published.
pub(super) async fn check_later_batches(
    writer: &Worker,
    findings: &mut [Value],
    first: &[Value],
) -> Result<()> {
    // Neither side has a `rev` yet, as in plans written before it existed.
    assert_current(first, &findings[0], Some(&first[0]));
    repair(writer, &mut findings[..REPAIRED]).await?;
    let findings = &*findings;
    try_join_all(
        ["minos", "rhadamanthus", "aeacus"]
            .map(|judge| async move { check_judge(writer, judge, findings, first).await }),
    )
    .await?;
    Ok(())
}

/// Correct the evidence in the owners' notes and raise each `rev`.
async fn repair(writer: &Worker, findings: &mut [Value]) -> Result<()> {
    for finding in findings.iter_mut() {
        finding["rev"] = json!(2);
        finding["evidence"] = json!("corrected failure case ".repeat(40));
    }
    try_join_all(findings.chunks(4).map(|local| async move {
        let id = local[0]["id"].as_str().context("finding ID")?;
        let reviewer = id.strip_suffix("-F0").context("first finding's ID")?;
        let name = format!("findings-{reviewer}");
        let mut note = writer.read(&name).await?;
        note["findings"] = json!(local);
        ensure!(note.to_string().len() < PAGE_BUDGET, "note exceeds budget");
        writer.replace(&name, &note).await?;
        assert_eq!(writer.read(&name).await?, note);
        anyhow::Ok(())
    }))
    .await?;
    Ok(())
}

async fn check_judge(
    writer: &Worker,
    judge: &str,
    findings: &[Value],
    first: &[Value],
) -> Result<()> {
    let name = format!("discourse-{judge}");
    // Votes on the original text don't count for the corrected findings.
    assert_current(first, &findings[0], None);
    assert_current(first, &findings[REPAIRED], Some(&first[REPAIRED]));

    let mut second = Batch {
        votes: findings[..REPAIRED]
            .iter()
            .map(|finding| vote(finding, 2, "verified the correction"))
            .collect(),
        referrals: vec![referral(judge, 1)],
    };
    second
        .votes
        .push(vote(&findings[REVOTED], 1, "checked again after a retry"));
    let root = write_continuations(writer, judge, "r2", &second).await?;
    let on_root = root["verdicts"].as_array().context("root votes")?.len();
    assert!(
        on_root < second.votes.len(),
        "the new votes fit in the root"
    );
    // Interrupted here, the review still has every earlier vote.
    assert_eq!(writer.read_pages(&name, "verdicts").await?, first);
    publish_root(writer, &name, &root).await?;

    let votes = [second.votes.as_slice(), first].concat();
    check_chain(writer, &name, &votes, &second.referrals).await?;
    assert_current(&votes, &findings[0], Some(&second.votes[0]));
    assert_current(&votes, &findings[REVOTED], second.votes.last());
    assert_current(&votes, &findings[REPAIRED], Some(&first[REPAIRED]));

    let on_root = referral(judge, 2);
    let (root_votes, votes) = overfill_root(writer, &name, findings, votes, &on_root).await?;
    let third = Batch {
        votes: vec![
            vote(&findings[0], 2, "weighed the referral"),
            // Newest, but for the text before the correction.
            vote(&findings[1], 1, "late vote on the old text"),
        ],
        referrals: vec![referral(judge, 3)],
    };
    let root = write_continuations(writer, judge, "r3", &third).await?;
    let copy = writer.read(&format!("{name}-r3-1")).await?;
    let copied = copy["verdicts"].as_array().context("copied votes")?.len();
    assert!(copied < root_votes, "the copied root wasn't split");
    publish_root(writer, &name, &root).await?;

    let votes = [third.votes.as_slice(), &votes].concat();
    let referrals = [third.referrals, vec![on_root], second.referrals].concat();
    check_chain(writer, &name, &votes, &referrals).await?;
    assert_current(&votes, &findings[0], Some(&third.votes[0]));
    assert_current(&votes, &findings[1], Some(&second.votes[1]));
    Ok(())
}

/// Leave the root over budget, as a writer that misjudged its size would. The
/// copy drops `judge`, so a root within budget always fits in one
/// continuation. The root also gets a referral, which the next batch has to
/// copy. Returns the root's vote count and the whole chain's votes.
async fn overfill_root(
    writer: &Worker,
    name: &str,
    findings: &[Value],
    votes: Vec<Value>,
    referral: &Value,
) -> Result<(usize, Vec<Value>)> {
    let mut root = writer.read(name).await?;
    let extra: Vec<_> = findings[REPAIRED..2 * REPAIRED]
        .iter()
        .map(|finding| vote(finding, 1, "checked again"))
        .collect();
    let mut root_votes = extra.clone();
    root_votes.extend_from_slice(root["verdicts"].as_array().context("root votes")?);
    root["verdicts"] = json!(root_votes);
    let referrals = root["referrals"].as_array_mut().context("root referrals")?;
    referrals.insert(0, referral.clone());
    ensure!(root.to_string().len() > PAGE_BUDGET, "root fits its budget");
    writer.replace(name, &root).await?;
    Ok((root_votes.len(), [extra, votes].concat()))
}

/// Write everything but the root, last page first: the new votes that don't
/// fit in the root, then a copy of the current root. Returns the new root.
async fn write_continuations(
    writer: &Worker,
    judge: &str,
    round: &str,
    batch: &Batch,
) -> Result<Value> {
    let name = format!("discourse-{judge}");
    let old = writer.read(&name).await?;
    let old_votes = old["verdicts"].as_array().context("root votes")?;
    let no_referrals = Vec::new();
    let old_referrals = old["referrals"].as_array().unwrap_or(&no_referrals);
    let mut pages = split(&batch.votes, &batch.referrals);
    let mut root = pages.remove(0);
    pages.extend(split(old_votes, old_referrals));
    let mut next = old["next"].clone();
    for (index, mut page) in pages.into_iter().enumerate().rev() {
        page["next"] = next;
        let id = format!("{name}-{round}-{}", index + 1);
        writer.write(&id, page).await?;
        next = json!(id);
    }
    root["judge"] = json!(judge);
    root["next"] = next;
    Ok(root)
}

async fn publish_root(writer: &Worker, name: &str, root: &Value) -> Result<()> {
    ensure!(root.to_string().len() < PAGE_BUDGET, "root exceeds budget");
    writer.replace(name, root).await
}

/// Fill pages in order, starting a new one when the next entry doesn't fit.
fn split(votes: &[Value], referrals: &[Value]) -> Vec<Value> {
    // Room for the `judge` and `next` fields added afterwards.
    let budget = PAGE_BUDGET - 256;
    let entries = votes
        .iter()
        .map(|vote| ("verdicts", vote))
        .chain(referrals.iter().map(|referral| ("referrals", referral)));
    let mut pages = Vec::new();
    let mut page = json!({"verdicts":[],"referrals":[]});
    for (field, entry) in entries {
        if page.to_string().len() + entry.to_string().len() >= budget {
            pages.push(page);
            page = json!({"verdicts":[],"referrals":[]});
        }
        page[field]
            .as_array_mut()
            .expect("entries")
            .push(entry.clone());
    }
    pages.push(page);
    pages
}

/// Every page is within budget, and nothing was lost or reordered.
async fn check_chain(
    reader: &Worker,
    name: &str,
    votes: &[Value],
    referrals: &[Value],
) -> Result<()> {
    let pages = reader.read_chain(name).await?;
    assert!(pages
        .iter()
        .all(|page| page.to_string().len() < PAGE_BUDGET));
    assert_eq!(entries(&pages, "verdicts"), votes);
    assert_eq!(entries(&pages, "referrals"), referrals);
    Ok(())
}

fn entries(pages: &[Value], field: &str) -> Vec<Value> {
    pages
        .iter()
        .filter_map(|page| page[field].as_array())
        .flatten()
        .cloned()
        .collect()
}

#[track_caller]
fn assert_current(votes: &[Value], finding: &Value, expected: Option<&Value>) {
    let revision = |record: &Value| match &record["rev"] {
        Value::Null => Some(1),
        rev => rev.as_u64(),
    };
    let current = votes
        .iter()
        .find(|vote| vote["id"] == finding["id"] && revision(vote) == revision(finding));
    assert_eq!(current, expected);
}

fn vote(finding: &Value, rev: u64, reason: &str) -> Value {
    json!({"id":finding["id"],"rev":rev,"vote":"confirm","reason":reason})
}

fn referral(judge: &str, number: usize) -> Value {
    json!({
        "id": format!("{judge}-R{number}"),
        "path": "src/file-0.rs",
        "category": "Potential issue",
        "evidence": "the caller ignores the error",
        "impact": "a failed write looks successful",
        "fix": "return the error"
    })
}
