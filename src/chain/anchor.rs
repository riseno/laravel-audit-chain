//! Anchors: a chain's head written to a disk out of the database's reach, such as a bucket with
//! Object Lock, and sent to each sink. A later rewrite of the chain, hashes and head included,
//! doesn't match the anchor, and its hash commits to every event before it.

use laravel::storage::{self, Disk};
use laravel::stream::TryStreamExt;

use crate::chain::hash::to_the_second;
use crate::events::ChainAnchored;
use crate::models::head::HeadRow;
use crate::service_provider::settings;
use crate::{Anchor, Chain, Error};

impl Chain {
    /// Writes the chain's head to the anchor disk, as
    /// `audit-anchors/{organization_id}/{seq:020}.json`, and sends it to each sink. `None` for a
    /// chain with no events yet. At a head that's anchored already, it writes nothing and returns
    /// that anchor, so a re-run is safe, and a bucket that refuses overwrites isn't asked to.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// if let Some(anchor) = laravel_audit_chain::Chain::current().anchor().await? {
    ///     println!("seq {} anchored at {}", anchor.seq, anchor.path);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::NoAnchorDisk`] without an anchor disk, a sink's error, the disk's, and those of
    /// [`head`](Self::head).
    pub async fn anchor(self) -> laravel::Result<Option<Anchor>> {
        self.run(anchor).await
    }
}

async fn anchor(organization_id: i64) -> laravel::Result<Option<Anchor>> {
    let settings = settings().await?;
    let disk = disk(settings.anchor_disk.as_deref())?.ok_or(Error::NoAnchorDisk)?;
    let head = HeadRow::query()
        .filter(HeadRow::organization_id.eq(organization_id))
        .first()
        .await?;
    let Some(head) = head else {
        return Ok(None);
    };
    let Some(event_id) = head.last_event_id else {
        return Ok(None);
    };
    let path = path(organization_id, head.seq);
    if disk.exists(&path).await? {
        return Ok(Some(read(&disk, &path).await?));
    }
    let anchor = Anchor {
        organization_id,
        seq: head.seq,
        hash: head.hash,
        event_id,
        anchored_at: to_the_second(laravel::now().timestamp()),
        path,
    };
    disk.put(&anchor.path, serde_json::to_vec_pretty(&anchor)?)
        .await?;
    for sink in &settings.sinks {
        sink.anchor(&anchor).await?;
    }
    ChainAnchored {
        organization_id,
        seq: anchor.seq,
        path: anchor.path.clone(),
    }
    .dispatch()
    .await?;
    Ok(Some(anchor))
}

/// Chain `organization_id`'s anchors, oldest first, each with the seq its file's name says: none
/// without an anchor disk. A file that isn't named as an anchor is left out, and one that is and
/// can't be read is [`Error::UnreadableAnchor`].
pub(crate) async fn anchors(organization_id: i64) -> laravel::Result<Vec<(i64, Anchor)>> {
    let Some(disk) = disk(settings().await?.anchor_disk.as_deref())? else {
        return Ok(Vec::new());
    };
    let mut files: Vec<(i64, String)> = disk
        .files(&format!("audit-anchors/{organization_id}"))
        .try_collect::<Vec<String>>()
        .await?
        .into_iter()
        .filter_map(|file| Some((seq_of(&file)?, file)))
        .collect();
    files.sort_unstable();
    // ponytail: reads every anchor on each verify, 365 a year when daily; keep a verified-up-to
    // mark out of the database's reach if chains anchor far more often.
    let mut anchors = Vec::with_capacity(files.len());
    for (seq, file) in files {
        anchors.push((seq, read(&disk, &file).await?));
    }
    Ok(anchors)
}

/// The anchor file at `path`, or an error that names it.
async fn read(disk: &Disk, path: &str) -> laravel::Result<Anchor> {
    disk.json(path).await.map_err(|error| {
        Error::UnreadableAnchor {
            path: path.to_owned(),
            reason: error.to_string(),
        }
        .into()
    })
}

fn disk(name: Option<&str>) -> laravel::Result<Option<Disk>> {
    name.map(storage::disk).transpose()
}

/// Where the anchor of chain `organization_id` at `seq` is written on the anchor disk, the seq
/// padded so the file names sort as the seqs do.
fn path(organization_id: i64, seq: i64) -> String {
    format!("audit-anchors/{organization_id}/{seq:020}.json")
}

/// The seq an anchor file's name says, `None` for a file that isn't an anchor.
fn seq_of(file: &str) -> Option<i64> {
    file.rsplit('/').next()?.strip_suffix(".json")?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_files_sort_as_their_seqs() {
        assert_eq!(path(7, 42), "audit-anchors/7/00000000000000000042.json");
        assert_eq!(seq_of(&path(7, 42)), Some(42));
        assert!(path(0, 9) < path(0, 10));
        assert_eq!(seq_of("audit-anchors/7/notes.txt"), None);
        assert_eq!(seq_of("audit-anchors/7/latest.json"), None);
    }
}
