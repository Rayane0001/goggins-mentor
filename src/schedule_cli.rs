//! `goggins schedule`: requests goggins runs by itself.

use clap::Subcommand;
use goggins::{creds, paths::Paths};
use serde_json::{Value, json};

use crate::client::{api_addr, request, task_token};

#[derive(Subcommand)]
pub enum ScheduleCmd {
    List,
    /// Run a request at the times a systemd calendar expression names.
    Add {
        calendar: String,
        title: String,
        #[arg(required = true)]
        request: Vec<String>,
    },
    Remove {
        id: String,
    },
}

pub fn run(paths: &Paths, command: ScheduleCmd) -> anyhow::Result<()> {
    // Inside a request the agent only holds that request's token.
    let (token, base) = match task_token() {
        Ok(token) => (token, "/agents/schedules"),
        Err(_) => (creds::api_token(paths)?, "/schedules"),
    };
    let send = |method: &str, path: &str, body: Option<&Value>| {
        request(api_addr()?, &token, method, path, body)
    };
    match command {
        ScheduleCmd::List => {
            for s in send("GET", base, None)?.as_array().into_iter().flatten() {
                print(s);
            }
        }
        ScheduleCmd::Add {
            calendar,
            title,
            request,
        } => {
            let body = json!({ "calendar": calendar, "title": title, "prompt": request.join(" ") });
            print(&send("POST", base, Some(&body))?);
        }
        ScheduleCmd::Remove { id } => {
            send("POST", &format!("{base}/{id}/remove"), None)?;
        }
    }
    Ok(())
}

fn print(s: &Value) {
    let text = |k: &str| s[k].as_str().unwrap_or_default().to_owned();
    let state = if s["enabled"] == true { "" } else { " (paused)" };
    println!("{} [{}] {}{state}", text("id"), text("calendar"), text("title"));
}
