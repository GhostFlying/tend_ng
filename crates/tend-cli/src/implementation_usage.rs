use anyhow::{Context, Result, ensure};
use std::{env, io, time::Duration};

const USAGE: &str = "Usage: tend agent implementation-usage [--range last_7_days|all]
  [--source router|owner --category ID | --source additional]
  [--as-of UNIX_SECONDS --through SEQ [--before CURSOR]]

The default returns summary counts and shares per source for the last 7 days.
Use source and category for first-dispatch Issues, or source additional for
claimed additional-work delegations. Reuse window.range and window.as_of and
the matching sequence bound (window.through or additional_delegations.through
in the summary, or window.through in the detail). Pass next_before for each
later page. Timestamps use Asia/Shanghai in Web.";

pub fn run(args: &[String]) -> Result<()> {
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    ensure!(args.len().is_multiple_of(2), "{USAGE}");
    let base =
        env::var("TEND_URL").unwrap_or_else(|_| format!("http://{}", protocol::DEFAULT_LISTEN));
    let token = env::var(protocol::TOKEN_ENV).context("TEND_TOKEN is required")?;
    ensure!(!token.is_empty(), "TEND_TOKEN is empty");
    let http = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(10))
        .build();
    let path = format!(
        "{}{}",
        base.trim_end_matches('/'),
        protocol::IMPLEMENTATION_USAGE_PATH
    );
    let mut request = http
        .get(&path)
        .set("Authorization", &format!("Bearer {token}"));
    for pair in args.chunks_exact(2) {
        let name = match pair[0].as_str() {
            "--range" => "range",
            "--source" => "source",
            "--category" => "category",
            "--as-of" => "as_of",
            "--through" => "through",
            "--before" => "before",
            _ => anyhow::bail!("{USAGE}"),
        };
        request = request.query(name, &pair[1]);
    }
    let response = super::checked(request.call())?;
    io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
    println!();
    Ok(())
}
