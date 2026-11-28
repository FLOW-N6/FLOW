//! `flowN6 model-check [--net local|model] [--json]`: does the configured model answer?
//!
//! Reads the same environment as `contribute` (`FLOWN6_PROVIDER`, `FLOWN6_MODEL`, `FLOWN6_BASE_URL`,
//! keys) and sends two tiny requests: one plain, one offering a tool. Nothing from an image is sent.
//! The "Test model" button of FLOW Identify runs this command.

use crate::out::{self, CliResult};
use flown6_contrib::model::{ModelConfig, NetLevel};

#[derive(clap::Args)]
pub struct Args {
    /// What may be reached, as with `contribute`: a model outside this level is not contacted.
    #[arg(long, default_value = "model")]
    pub net: NetLevel,
    /// Seconds to wait per request (a local model may have to be loaded first).
    #[arg(long, default_value_t = 90)]
    pub timeout: u64,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let model = ModelConfig::from_env().map_err(super::mcp::contrib_error)?;
    model
        .allowed_hosts(a.net)
        .map_err(super::mcp::contrib_error)?;
    let r = model
        .check(std::time::Duration::from_secs(a.timeout.max(1)))
        .map_err(super::mcp::contrib_error)?;
    if json {
        return out::json("model_check", &r);
    }
    println!("{}: answers ({} ms)", r.label, r.ms);
    match (&r.tools, &r.tools_error) {
        (true, _) => println!("tool calls: yes"),
        (false, Some(e)) => println!("tool calls: no ({e})"),
        (false, None) => println!("tool calls: no (the model did not call the offered tool)"),
    }
    match r.context {
        Some(n) if n < r.context_min => println!(
            "context window: {n} tokens – too small, load the model with at least {} (32000 or more is sensible)",
            r.context_min
        ),
        Some(n) => println!("context window: {n} tokens"),
        None => {}
    }
    Ok(())
}
