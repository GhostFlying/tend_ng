use crate::{feishu::provider_process, store::Store};
use anyhow::{Context, Result, ensure};
use protocol::PullRef;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

pub(super) fn spawn(db: &Path, cli: PathBuf) -> Result<()> {
    let mut store = Store::open(db)?;
    thread::Builder::new()
        .name("cq-review-groups".into())
        .spawn(move || {
            loop {
                if poll(&mut store, &cli).is_err() {
                    eprintln!("CQ review group discovery cycle failed");
                }
                thread::sleep(Duration::from_secs(10));
            }
        })?;
    Ok(())
}

fn poll(store: &mut Store, cli: &Path) -> Result<()> {
    let Some(url) = store.due_review_group_watch()? else {
        return Ok(());
    };
    let mr = PullRef::parse(&url).context("invalid linked MR")?;
    let groups = (|| {
        let mut command = provider_process::supervisor_command(
            cli,
            Duration::from_secs(25),
            Duration::from_millis(250),
        )?;
        command.args([
            "cq",
            "change",
            "show",
            "--repo",
            &mr.repository,
            "--change",
            &mr.number.to_string(),
        ]);
        let output = provider_process::start(command)?.output(None)?;
        parse(&mr, std::str::from_utf8(&output)?)
    })();
    match groups {
        Ok(groups) => store.observe_review_groups(&url, Ok(&groups)),
        Err(err) => store.observe_review_groups(&url, Err(&format!("cq change show: {err}"))),
    }
}

fn parse(mr: &PullRef, output: &str) -> Result<BTreeSet<String>> {
    fn field<'a>(output: &'a str, label: &str) -> Result<Option<&'a str>> {
        let mut fields = output.lines().filter_map(|line| line.strip_prefix(label));
        let value = fields.next().map(str::trim);
        ensure!(fields.next().is_none(), "duplicate CQ field");
        Ok(value)
    }
    ensure!(
        field(output, "Web URL:")? == Some(mr.url().as_str())
            && field(output, "External ID:")? == Some(mr.number.to_string().as_str()),
        "CQ MR identity mismatch"
    );
    let groups = field(output, "Review Groups:")?;
    // Titles and other free text occur above the status section. Only the
    // trailing CQ metadata can establish a group association.
    let (_, status) = output
        .rsplit_once("\nSubmitted To Upstream:")
        .context("missing CQ status")?;
    let (metadata, _) = status
        .split_once("\nUpdated Time:")
        .context("incomplete CQ detail")?;
    ensure!(
        field(metadata, "Review Groups:")? == groups,
        "misplaced CQ review group"
    );
    let mut result = BTreeSet::new();
    for id in groups
        .unwrap_or("")
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
    {
        ensure!(
            protocol::valid_feishu_chat_id(id),
            "invalid CQ review group"
        );
        result.insert(id.to_owned());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_requested_cq_change_can_supply_groups() {
        let mr = PullRef::parse("https://code.byted.org/lynx/template-assembler/merge_requests/17")
            .unwrap();
        let empty = format!(
            "External ID: 17\nTitle: sample\nWeb URL: {}\nSubmitted To Upstream: false\nUpdated Time: now",
            mr.url()
        );
        assert!(parse(&mr, &empty).unwrap().is_empty());
        let multi = empty.replace(
            "Updated Time:",
            "Review Groups: oc_a, oc_b, oc_a\nUpdated Time:",
        );
        assert_eq!(
            parse(&mr, &multi).unwrap(),
            ["oc_a".to_owned(), "oc_b".to_owned()].into()
        );
        for wrong in [
            multi.replace("17", "18"),
            multi.replace("lynx/", "other/"),
            multi.replace("oc_b", "malformed"),
            empty.replace("Title: sample", "Title: sample\nReview Groups: oc_in_title"),
            multi.replace("Updated Time:", "External ID: 17\nUpdated Time:"),
        ] {
            assert!(parse(&mr, &wrong).is_err());
        }
    }
}
