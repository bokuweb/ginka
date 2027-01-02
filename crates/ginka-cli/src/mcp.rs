//! `ginka mcp`: the bridge an agent talks to, over stdio.
//!
//! The tools and what each stands for are `ginka-core::mcp`'s. What is here is
//! the conversation itself and where a call goes: this machine's daemon, or,
//! when it names a `host`, the one on that machine (`docs/hosts.md`).

use crate::hosts;
use anyhow::{Context, Result};
use ginka_client::{Client, Discovery};
use ginka_core::hosts::Hosts;
use ginka_core::{Paths, mcp};
use ginka_protocol::SessionId;
use ginka_protocol::rpc::Request;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead as _, Write as _};
use std::time::Duration;

/// How long an agent waits to hear from the machines it asks about. Shorter
/// than a person's wait: its client gives a tool call about a minute.
const CHECK_LIMIT: Duration = Duration::from_secs(20);

/// The machines the reader lets agents use. A registry that cannot be read
/// offers none; a call that names one says why.
fn open_to_agents(paths: &Paths) -> Vec<String> {
    Hosts::load(paths)
        .unwrap_or_default()
        .hosts
        .into_iter()
        .filter(|(_, host)| host.agents)
        .map(|(name, _)| name)
        .collect()
}

/// Speak MCP on stdin and stdout until the agent closes them.
///
/// Line-delimited JSON, one message per line, which is the stdio transport the
/// spec describes. Every tool call becomes a daemon request, so an agent has
/// exactly the capabilities a person does (`AGENTS.md` rule 3).
///
/// The daemon is connected to lazily, on the first call rather than at start:
/// an agent that lists the tools and never uses one should not have started a
/// daemon by asking.
pub fn serve(paths: &Paths, here: &Discovery) -> Result<()> {
    let input = std::io::stdin();
    let mut output = std::io::stdout();
    let mut clients: HashMap<Option<String>, Client> = HashMap::new();
    let linked = open_to_agents(paths);
    // Set by the daemon when it started this bridge for a session: what signs
    // this agent's tickets and messages.
    let caller = std::env::var(ginka_core::tools::SESSION_ENV)
        .ok()
        .filter(|id| !id.trim().is_empty())
        .map(ginka_protocol::SessionId);

    for line in input.lock().lines() {
        let line = line.context("reading the agent's message")?;
        if line.trim().is_empty() {
            continue;
        }
        let message: serde_json::Value = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(error) => {
                // Nothing to answer to: a message that did not parse has no id
                // to reply against, so the error carries a null one.
                let reply =
                    mcp::error(serde_json::Value::Null, mcp::PARSE_ERROR, error.to_string());
                writeln!(output, "{reply}")?;
                output.flush()?;
                continue;
            }
        };
        let method = message
            .get("method")
            .and_then(|method| method.as_str())
            .unwrap_or_default()
            .to_string();
        let id = message.get("id").cloned();
        // A notification has no id and takes no answer -- writing one back is
        // how a client ends up waiting for a reply to nothing.
        let Some(id) = id else {
            continue;
        };

        let reply = match method.as_str() {
            "initialize" => mcp::reply(id, mcp::server_info_as(caller.as_ref(), &linked)),
            "tools/list" => mcp::reply(id, mcp::tool_list(&linked)),
            "ping" => mcp::reply(id, serde_json::json!({})),
            "tools/call" => {
                let empty = serde_json::json!({});
                let params = message.get("params").unwrap_or(&empty);
                let name = params
                    .get("name")
                    .and_then(|name| name.as_str())
                    .unwrap_or_default();
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                let answered = smol::block_on(call(
                    paths,
                    here,
                    &mut clients,
                    name,
                    &arguments,
                    caller.as_ref(),
                ));
                match answered {
                    Ok(response) => mcp::reply(id, mcp::tool_result(response)),
                    Err(error) => mcp::reply(id, mcp::tool_failure(format!("{error:#}"))),
                }
            }
            other => mcp::error(
                id,
                mcp::METHOD_NOT_FOUND,
                format!("no method called {other}"),
            ),
        };
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
    Ok(())
}

/// Carry out one tool call.
///
/// Connections are kept by where they go. One that failed is let go, so the
/// next call reconnects rather than failing forever.
async fn call(
    paths: &Paths,
    here: &Discovery,
    clients: &mut HashMap<Option<String>, Client>,
    tool: &str,
    arguments: &Value,
    caller: Option<&SessionId>,
) -> Result<Value> {
    if tool == mcp::HOSTS {
        // Read afresh: a machine may have been linked since the agent started.
        let registry = Hosts::load(paths)?;
        let asked = registry
            .hosts
            .iter()
            .filter(|(_, host)| host.agents)
            .map(|(name, host)| hosts::ssh(name, host))
            .collect();
        let answers = hosts::check(paths, asked, CHECK_LIMIT).await;
        return Ok(json!({
            "this_machine": ginka_core::machine::probe(),
            "hosts": answers,
        }));
    }

    let host = mcp::host_of(tool, arguments)?;
    // Looked up on every call, kept connection or not: taking a machine away
    // from agents has to hold for the ones already running.
    let far = match &host {
        Some(name) => Some(hosts::ssh(name, Hosts::load(paths)?.for_agent(name)?)),
        None => None,
    };
    // The caller is a session of this machine's daemon; another has never
    // heard of it, and so nothing there is signed with its id.
    let caller = caller.filter(|_| host.is_none());
    let waiting = (tool == mcp::SESSION_WAIT)
        .then(|| mcp::wait_arguments(arguments))
        .transpose()?;
    // Read before connecting: a call that is wrong should not start a daemon.
    let request = match waiting {
        Some(_) => None,
        None => Some(mcp::request_as(tool, arguments, caller)?),
    };

    // A fresh stream cannot contain a result left over from an earlier call.
    let generating = matches!(request, Some(Request::GenerateCommitMessage { .. }));
    let kept = clients.remove(&host).filter(|_| !generating);
    let client = match (kept, far) {
        (Some(client), _) => client,
        (None, None) => crate::connect(here).await?,
        (None, Some(far)) => hosts::connect(paths, far).await?,
    };
    let answer = match (waiting, request) {
        (Some((session, limit)), _) => {
            serde_json::to_value(client.wait_for_session(&session, limit).await?)?
        }
        (
            _,
            Some(Request::GenerateCommitMessage {
                workspace,
                agent,
                staged,
                paths: selected_paths,
                ..
            }),
        ) => {
            let message = client
                .generate_commit_message(workspace, agent, staged, selected_paths)
                .await?;
            json!({ "message": message })
        }
        (_, Some(request)) => {
            let response = client
                .request(request)
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            serde_json::to_value(response)?
        }
        (None, None) => unreachable!("a call is a wait or a request"),
    };
    clients.insert(host, client);
    Ok(answer)
}
