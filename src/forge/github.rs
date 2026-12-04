use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::forge::http::{self, Auth};
use crate::forge::{
    CreateChangeRequest, ForgeKind, ForgeTokens, RemoteChange, RemoteInfo, token_from_env,
    token_from_file,
};

const HINT: &str = " (private repository or missing token? set [forge.github] token, GITHUB_TOKEN, GH_TOKEN or ~/.config/f-terminal/github-token)";

pub fn list_open(remote: &RemoteInfo, tokens: &ForgeTokens) -> Result<Vec<RemoteChange>> {
    let mut changes = Vec::new();

    for page in 1..=10 {
        let url = format!(
            "{}/repos/{}/pulls?state=open&per_page=100&page={page}&sort=updated&direction=desc",
            remote.api_base, remote.path
        );
        let body = http::get(
            &url,
            "application/vnd.github+json",
            token(tokens).map(Auth::Bearer),
            "GitHub",
            HINT,
        )?;
        let mut page_changes = parse_list(&body)?;
        let count = page_changes.len();
        changes.append(&mut page_changes);
        if count < 100 {
            break;
        }
    }

    Ok(changes)
}

pub fn diff(remote: &RemoteInfo, id: u64, tokens: &ForgeTokens) -> Result<String> {
    let url = format!("{}/repos/{}/pulls/{id}", remote.api_base, remote.path);
    http::get(
        &url,
        "application/vnd.github.v3.diff",
        token(tokens).map(Auth::Bearer),
        "GitHub",
        HINT,
    )
}

pub fn create(
    remote: &RemoteInfo,
    request: &CreateChangeRequest,
    tokens: &ForgeTokens,
) -> Result<RemoteChange> {
    let url = format!("{}/repos/{}/pulls", remote.api_base, remote.path);
    let payload = serialize_create_request(request)?;
    let body = http::post_json(
        &url,
        "application/vnd.github+json",
        token(tokens).map(Auth::Bearer),
        &payload,
        "GitHub",
        HINT,
    )?;
    parse_single(&body)
}

pub fn serialize_create_request(request: &CreateChangeRequest) -> Result<String> {
    #[derive(Serialize)]
    struct Payload<'a> {
        title: &'a str,
        body: &'a str,
        head: &'a str,
        base: &'a str,
        draft: bool,
    }
    serde_json::to_string(&Payload {
        title: &request.title,
        body: &request.body,
        head: &request.source_branch,
        base: &request.target_branch,
        draft: request.draft,
    })
    .context("could not serialize GitHub pull request payload")
}

pub fn parse_single(body: &str) -> Result<RemoteChange> {
    let pull: GithubPull =
        serde_json::from_str(body).context("could not parse the GitHub pull request response")?;
    Ok(RemoteChange::from(pull))
}

pub fn parse_list(body: &str) -> Result<Vec<RemoteChange>> {
    let pulls: Vec<GithubPull> =
        serde_json::from_str(body).context("could not parse the GitHub pull request list")?;
    Ok(pulls.into_iter().map(RemoteChange::from).collect())
}

#[derive(Deserialize)]
struct GithubPull {
    number: u64,
    title: String,
    user: Option<GithubUser>,
    head: GithubRef,
    base: GithubRef,
    #[serde(default)]
    draft: bool,
    #[serde(default, alias = "html_url")]
    web_url: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Deserialize)]
struct GithubUser {
    login: String,
}

#[derive(Deserialize)]
struct GithubRef {
    #[serde(rename = "ref")]
    name: String,
}

impl From<GithubPull> for RemoteChange {
    fn from(pull: GithubPull) -> Self {
        Self {
            id: pull.number,
            title: pull.title,
            author: pull
                .user
                .map(|user| user.login)
                .unwrap_or_else(|| "ghost".to_owned()),
            source_branch: pull.head.name,
            target_branch: pull.base.name,
            draft: pull.draft,
            web_url: pull.web_url,
            updated_at: pull.updated_at,
            forge: ForgeKind::GitHub,
        }
    }
}

fn token(tokens: &ForgeTokens) -> Option<String> {
    tokens
        .github
        .clone()
        .or_else(|| token_from_env(&["GITHUB_TOKEN", "GH_TOKEN"]))
        .or_else(|| token_from_file("github-token"))
        .or_else(|| {
            static GH_TOKEN: OnceLock<Option<String>> = OnceLock::new();
            GH_TOKEN
                .get_or_init(|| {
                    let output = crate::process::command("gh")
                        .args(["auth", "token"])
                        .output()
                        .ok()?;
                    if output.status.success() {
                        let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                        if !token.is_empty() {
                            return Some(token);
                        }
                    }
                    None
                })
                .clone()
        })
}

#[cfg(test)]
#[path = "../tests/forge/github.rs"]
mod tests;
