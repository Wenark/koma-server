use axum::http::header::{AUTHORIZATION, LOCATION, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use super::error::text;
use super::request::{basic_credentials, url_encode};
use super::{LoginGuard, LoginScope, ServerDeps, Session};
use crate::config::ServerConfig;
use crate::user::jwt::{AuthMode, session_valid};
use crate::webui;

#[allow(clippy::struct_excessive_bools)]
pub struct GateInput<'a> {
    pub method: &'a Method,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub mode: AuthMode,
    pub subpath: &'a str,
    pub api: bool,
    pub basic_valid: bool,
    pub is_ws: bool,
}

pub enum Gate {
    Continue(Vec<String>),
    Respond(Response),
}

#[must_use]
pub fn is_api(subpath: &str, path: &str) -> bool {
    if !webui::is_defined(subpath) {
        return path.starts_with("/api/");
    }
    path.starts_with(&webui::maybe_add_as_prefix(subpath, "/api/"))
}

#[must_use]
pub fn basic_valid(config: &ServerConfig, headers: &HeaderMap) -> bool {
    basic_credentials(headers)
        .is_some_and(|(user, password)| credentials_match(config, &user, &password))
}

pub(super) fn too_many_attempts(wait: u64) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(RETRY_AFTER, wait.to_string())],
        "Too many failed logins",
    )
        .into_response()
}

pub(super) fn check_basic(
    config: &ServerConfig,
    headers: &HeaderMap,
    mode: AuthMode,
    guard: &LoginGuard,
) -> Result<bool, u64> {
    if mode == AuthMode::None
        || !headers
            .get(AUTHORIZATION)
            .is_some_and(|value| value.as_bytes().starts_with(b"Basic "))
    {
        return Ok(false);
    }
    let attempt = guard.begin(LoginScope::Basic)?;
    let valid = basic_valid(config, headers);
    if !valid {
        attempt.fail();
    }
    Ok(valid)
}

pub(super) fn credentials_match(config: &ServerConfig, user: &str, password: &str) -> bool {
    !user.is_empty()
        && !password.is_empty()
        && config.with_str("authUsername", |expected| expected == user) == Some(true)
        && config.with_str("authPassword", |expected| expected == password) == Some(true)
}

pub fn before_matched(deps: &ServerDeps, session: &Session, input: &GateInput<'_>) -> Gate {
    if input.is_ws {
        if input.path == "/api/v1/webview" {
            return Gate::Continue(Vec::new());
        }
        return basic_gate(input.mode, input.basic_valid);
    }
    if !requires_authentication(input.method, input.path, input.subpath) {
        return Gate::Continue(Vec::new());
    }
    if input.mode == AuthMode::SimpleLogin && !cookie_valid(deps, session) && !input.api {
        return redirect_to_login(input.path, input.query, input.subpath);
    }
    if input.mode == AuthMode::BasicAuth && !input.basic_valid {
        return unauthorized();
    }
    Gate::Continue(csrf_cookie(input.mode, session, input.subpath))
}

fn requires_authentication(method: &Method, path: &str, subpath: &str) -> bool {
    let is_manifest = ["/site.webmanifest", "/manifest.json", "/login.html"]
        .iter()
        .any(|name| {
            path == *name
                || (webui::is_defined(subpath) && path == webui::maybe_add_as_prefix(subpath, name))
        });
    let is_page_icon = path.strip_prefix('/').is_some_and(|rest| {
        !rest.contains('/')
            && [".png", ".jpg", ".ico"]
                .iter()
                .any(|ext| rest.ends_with(*ext))
    });
    *method != Method::OPTIONS && !is_page_icon && !is_manifest
}

pub(super) fn cookie_valid(deps: &ServerDeps, session: &Session) -> bool {
    session_valid(&deps.config, session.get("logged-in").as_deref())
}

fn basic_gate(mode: AuthMode, valid: bool) -> Gate {
    if mode == AuthMode::BasicAuth && !valid {
        unauthorized()
    } else {
        Gate::Continue(Vec::new())
    }
}

fn redirect_to_login(path: &str, query: Option<&str>, subpath: &str) -> Gate {
    let query = query.map_or_else(String::new, |query| format!("?{query}"));
    let target = url_encode(&format!("{path}{query}"));
    let login = webui::maybe_add_as_prefix(subpath, "/login.html");
    let location = format!("{login}?redirect={target}");
    Gate::Respond((StatusCode::SEE_OTHER, [(LOCATION, location)]).into_response())
}

fn unauthorized() -> Gate {
    let mut response = text(StatusCode::UNAUTHORIZED, "Unauthorized".to_owned());
    response
        .headers_mut()
        .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Basic"));
    Gate::Respond(response)
}

fn csrf_cookie(mode: AuthMode, session: &Session, subpath: &str) -> Vec<String> {
    if mode != AuthMode::BasicAuth || session.get("csrf-token").is_some() {
        return Vec::new();
    }
    let token = Uuid::new_v4().to_string();
    session.set("csrf-token", &token);
    let path = webui::maybe_add_as_prefix(subpath, "/");
    vec![format!(
        "suwayomi-basic-csrf={token}; Path={path}; HttpOnly; SameSite=Strict"
    )]
}
