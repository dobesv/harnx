// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    login_required,
    secrets::{constant_eq, digest, opaque},
    session::BrowserSession,
    Auth,
};
use crate::error::{Error, Result};
use axum::http::{header, HeaderMap, HeaderValue};

impl Auth {
    pub(super) fn cookie_value(headers: &HeaderMap, name: &str) -> Result<String> {
        let mut found = None;
        for header in headers.get_all(header::COOKIE) {
            let header = header.to_str().map_err(|_| login_required())?;
            for pair in header.split(';') {
                let Some((key, value)) = pair.trim().split_once('=') else {
                    continue;
                };
                if key == name {
                    if found.is_some() || !opaque(value) {
                        return Err(login_required());
                    }
                    found = Some(value.to_owned());
                }
            }
        }
        found.ok_or_else(login_required)
    }
    pub(super) fn session_key(&self, headers: &HeaderMap) -> Result<String> {
        require_browser_cookie_auth(headers)?;
        let token = Self::cookie_value(headers, &self.cookie_name)?;
        Ok(self.record_key("session", &token))
    }
    pub(super) fn record_key(&self, kind: &str, token: &str) -> String {
        format!("v1.{}.{kind}.{}", self.audience, digest(token))
    }
    pub(super) fn cookie(&self, name: &str, value: &str, seconds: u64) -> Result<HeaderValue> {
        let secure = if self.public_base.scheme() == "https" {
            "; Secure"
        } else {
            ""
        };
        HeaderValue::from_str(&format!(
            "{name}={value}; Path={}; Max-Age={seconds}; HttpOnly; SameSite=Lax{secure}",
            self.public_base.path()
        ))
        .map_err(|_| super::unavailable())
    }
    pub(super) fn safe_return(&self, value: Option<&str>) -> Result<String> {
        let Some(value) = value else {
            return Ok(self.public_base.to_string());
        };
        if value.len() > super::config::SAFE_RETURN_BYTES
            || !value.starts_with('/')
            || value.starts_with("//")
            || value.contains('\\')
            || value.bytes().any(|b| b.is_ascii_control())
        {
            return Err(Error::invalid("return path must stay under public base"));
        }
        let target = self
            .public_base
            .join(value)
            .map_err(|_| Error::invalid("invalid return path"))?;
        if !same_base_target(&self.public_base, &target) {
            return Err(Error::invalid("return path must stay under public base"));
        }
        Ok(target.into())
    }
    pub(super) fn check_origin(&self, headers: &HeaderMap) -> Result<()> {
        let mut origins = headers.get_all(header::ORIGIN).iter();
        let origin = origins.next().and_then(|v| v.to_str().ok());
        if origins.next().is_some() || origin != Some(self.origin.as_str()) {
            return Err(csrf_error());
        }
        Ok(())
    }
    pub(super) fn check_csrf(&self, headers: &HeaderMap, session: &BrowserSession) -> Result<()> {
        self.check_origin(headers)?;
        let mut tokens = headers.get_all("x-csrf-token").iter();
        let actual = tokens
            .next()
            .and_then(|v| v.to_str().ok())
            .ok_or_else(csrf_error)?;
        if tokens.next().is_some() || !constant_eq(actual, session.csrf.expose()) {
            return Err(csrf_error());
        }
        Ok(())
    }
}
fn csrf_error() -> Error {
    Error::new(
        axum::http::StatusCode::FORBIDDEN,
        "csrf_rejected",
        "same-origin request and CSRF token required",
    )
}

fn same_base_target(base: &url::Url, target: &url::Url) -> bool {
    target.origin() == base.origin()
        && target.path().starts_with(base.path())
        && target.fragment().is_none()
        && target.username().is_empty()
        && target.password().is_none()
}

fn require_browser_cookie_auth(headers: &HeaderMap) -> Result<()> {
    if headers.contains_key(header::AUTHORIZATION) {
        Err(login_required())
    } else {
        Ok(())
    }
}
