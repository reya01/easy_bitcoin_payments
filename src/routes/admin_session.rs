//! Admin login/logout/session endpoints (see `admin_auth` for the model).

use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::admin_auth as aa;
use crate::error::AppError;
use crate::routes::AppState;

fn secure(state: &AppState) -> bool {
    aa::is_secure(&state.config.public_base_url)
}

fn with_cookie(mut resp: Response, cookie: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(cookie) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn audit(conn: &rusqlite::Connection, action: &str, detail: &str) {
    if let Ok(Some(store)) = crate::store::first(conn) {
        let _ = crate::audit::record(conn, &store.id, action, Some(detail));
    }
}

/// `GET /admin/session` — is there a password, and am I signed in?
pub async fn session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    let token = aa::token_from_headers(&headers, secure(&state));
    let rp_ok = crate::routes::passkeys::rp_for_request(&state, &headers).is_ok();
    let (set, csrf, twofa, declined, paused, passkeys, passkey_first) = state
        .db
        .call(move |c| {
            let csrf = match token {
                Some(t) => aa::lookup_session(c, &t)?,
                None => None,
            };
            let set = aa::password_is_set(c)?;
            if csrf.is_some() {
                Ok((
                    set,
                    csrf,
                    crate::totp::is_enabled(c)?,
                    crate::totp::is_declined(c)?,
                    crate::shopkey::is_paused(c)?,
                    crate::passkey::any(c)?,
                    crate::passkey::is_passkey_first(c)?,
                ))
            } else {
                let passkey_first = if rp_ok {
                    crate::passkey::is_passkey_first(c)?
                } else {
                    false
                };
                Ok((set, None, false, false, false, false, passkey_first))
            }
        })
        .await?;
    // The 2FA flags are only for signed-in pages (the sign-in screen asks for
    // a code after the password is right, so it never needs them).
    // `passkey_first_login` is a single boolean telling the sign-in page whether
    // to offer one-tap passkey sign-in; it reveals no credential IDs or secrets.
    let signed_in = csrf.is_some();
    Ok(Json(json!({
        "password_set": set,
        "authenticated": signed_in,
        "csrf": csrf,
        "twofa": signed_in && twofa,
        "twofa_declined": signed_in && declined,
        "paused": signed_in && paused,
        "passkeys": signed_in && passkeys,
        "passkey_first": signed_in && passkey_first,
        "passkey_first_login": passkey_first && rp_ok,
    })))
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub password: String,
    /// 6-digit code (or a recovery code); only needed when two-step sign-in is on.
    #[serde(default)]
    pub code: Option<String>,
}

enum LoginOutcome {
    Session(aa::Session),
    /// Password right, second step needed. Carries the passkey options when there are passkeys,
    /// plus whether the owner is signing in on a newly switched custom domain where old passkeys
    /// won't work yet.
    NeedCode {
        passkey: Option<serde_json::Value>,
        passkey_domain_moved: bool,
    },
    WrongCode,
    Locked(String),
    Denied,
}

/// A correct code that already approved a protected action.
const SPENT_MSG: &str = "That code was already used for an action. Wait for the next code in your authenticator app (it changes every 30 seconds) and try again.";

/// Second-step check for actions that move money or hand out the backup.
/// Does nothing when two-step sign-in is off. Call it after the password check.
pub(crate) async fn check_second_step(
    state: &AppState,
    headers: &HeaderMap,
    code: Option<String>,
) -> Result<(), AppError> {
    // A passkey approval is only good for the signed-in session it was made in.
    let ticket_binding = crate::routes::passkeys::ticket_binding(
        &aa::token_from_headers(headers, secure(state)).unwrap_or_default(),
    );
    state
        .db
        .call(move |c| {
            if !crate::totp::is_enabled(c)? {
                return Ok(());
            }
            let Some(code) = code.filter(|x| !x.trim().is_empty()) else {
                return Err(AppError::BadRequest(
                    if crate::passkey::any(c)? {
                        "Enter the 6-digit code from your authenticator app, or use a passkey."
                    } else {
                        "Enter the 6-digit code from your authenticator app."
                    }
                    .into(),
                ));
            };
            // A passkey-first approval (`pkf:`) or normal second-step approval (`pk:`)
            // stands in for a code, once.
            if let Some(ticket) = code
                .trim()
                .strip_prefix(crate::routes::passkeys::TICKET_PREFIX_FIRST)
            {
                if !crate::passkey::is_passkey_first(c)? {
                    return Err(AppError::BadRequest(
                        "Passkey-only sign-in is turned off. Enter your 6-digit code or use your passkey again."
                            .into(),
                    ));
                }
                return match crate::passkey::challenges().take(
                    ticket,
                    crate::passkey::Purpose::PasswordlessStepUp,
                    &ticket_binding,
                    crate::util::now_unix(),
                ) {
                    Some(_) => Ok(()),
                    None => Err(AppError::BadRequest(
                        "That passkey approval expired or was already used. Use your passkey again."
                            .into(),
                    )),
                };
            }
            if let Some(ticket) = code
                .trim()
                .strip_prefix(crate::routes::passkeys::TICKET_PREFIX)
            {
                if !crate::passkey::any(c)? {
                    return Err(AppError::BadRequest(
                        "No passkeys are set up. Enter your 6-digit authenticator code instead."
                            .into(),
                    ));
                }
                return match crate::passkey::challenges().take(
                    ticket,
                    crate::passkey::Purpose::StepUp,
                    &ticket_binding,
                    crate::util::now_unix(),
                ) {
                    Some(_) => Ok(()),
                    None => Err(AppError::BadRequest(
                        "That passkey approval expired or was already used. Use your passkey again."
                            .into(),
                    )),
                };
            }
            match crate::totp::verify(c, &code, crate::util::now_unix(), true)? {
                crate::totp::Second::Ok => Ok(()),
                crate::totp::Second::Wrong => {
                    audit(c, "admin.2fa_failed", "wrong code on a protected action");
                    Err(AppError::BadRequest(
                        "That code isn't right. Check your authenticator app and try again.".into(),
                    ))
                }
                crate::totp::Second::Locked => Err(AppError::BadRequest(
                    crate::totp::locked_message(c, crate::util::now_unix())?,
                )),
                crate::totp::Second::Spent => Err(AppError::BadRequest(SPENT_MSG.into())),
            }
        })
        .await
}

/// Approve a protected action: either a passkey-first UV-verified ticket (`pkf:...`,
/// only valid when passkey-first mode is on) OR the admin password + second step
/// (keeping password + app code available as fallback).
pub(crate) async fn require_password_and_second_step(
    state: &AppState,
    headers: &HeaderMap,
    password: String,
    code: Option<String>,
) -> Result<(), AppError> {
    if let Some(ticket) = code
        .as_deref()
        .map(str::trim)
        .and_then(|s| s.strip_prefix(crate::routes::passkeys::TICKET_PREFIX_FIRST))
        .map(str::to_string)
    {
        let ticket_binding = crate::routes::passkeys::ticket_binding(
            &aa::token_from_headers(headers, secure(state)).unwrap_or_default(),
        );
        return state
            .db
            .call(move |c| {
                if !crate::passkey::is_passkey_first(c)? {
                    return Err(AppError::BadRequest(
                        "Passkey-only sign-in is turned off. Enter your admin password and code."
                            .into(),
                    ));
                }
                match crate::passkey::challenges().take(
                    &ticket,
                    crate::passkey::Purpose::PasswordlessStepUp,
                    &ticket_binding,
                    crate::util::now_unix(),
                ) {
                    Some(_) => Ok(()),
                    None => Err(AppError::BadRequest(
                        "That passkey approval expired or was already used. Use your passkey again."
                            .into(),
                    )),
                }
            })
            .await;
    }
    if password.len() > 1024 {
        return Err(AppError::BadRequest(
            "that admin password isn't right".into(),
        ));
    }
    let stored = state.db.call(|c| aa::stored_hash(c)).await?;
    if !aa::verify_login_slow(stored, password).await? {
        return Err(AppError::BadRequest(
            "that admin password isn't right".into(),
        ));
    }
    check_second_step(state, headers, code).await
}

/// `POST /admin/login`
pub async fn login(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Result<Response, AppError> {
    if req.password.len() > 1024 {
        return Err(AppError::Unauthorized);
    }
    let password = req.password;
    // 1. Read the stored hash (fast, inside the database lock).
    let stored = state.db.call(|c| aa::stored_hash(c)).await?;
    let checked_against = stored.clone();
    // 2. The slow PBKDF2 check runs on a blocking thread OUTSIDE the lock, so
    //    a flood of login attempts cannot stall invoices and checkout.
    let ok = aa::verify_login_slow(stored, password).await?;
    // 3. Record the outcome (fast, inside the lock).
    let code = req.code;
    // Passkeys can only be offered when the server's address allows them.
    let rp = crate::routes::passkeys::rp_for_request(&state, &headers).ok();
    let outcome = state
        .db
        .call(move |c| {
            if !ok {
                audit(c, "admin.login_failed", "wrong password");
                return Ok(LoginOutcome::Denied);
            }
            // The password was changed while this check ran: the old one no
            // longer signs in (it may be the very reason for the change).
            if aa::stored_hash(c)? != checked_against {
                audit(c, "admin.login_failed", "password changed during sign-in");
                return Ok(LoginOutcome::Denied);
            }
            // Password right. If two-step sign-in is on, a code is needed too.
            if crate::totp::is_enabled(c)? {
                let Some(code) = code.filter(|x| !x.trim().is_empty()) else {
                    let mut options = None;
                    let mut passkey_domain_moved = false;
                    if let Some(rp) = &rp {
                        let keys = crate::passkey::list(c)?;
                        if !keys.is_empty() {
                            let od = crate::own_domain::load(c)?;
                            passkey_domain_moved = passkey_needs_new_domain(&od, &rp.id, &keys);
                            let ids = keys
                                .into_iter()
                                .map(|p| p.credential_id)
                                .collect::<Vec<_>>();
                            let challenge = crate::passkey::challenges().issue(
                                crate::passkey::Purpose::SignIn,
                                crate::routes::passkeys::LOGIN_BINDING,
                                crate::util::now_unix(),
                            );
                            options = Some(crate::passkey::assertion_options(rp, &challenge, &ids));
                        }
                    }
                    return Ok(LoginOutcome::NeedCode {
                        passkey: options,
                        passkey_domain_moved,
                    });
                };
                match crate::totp::verify(c, &code, crate::util::now_unix(), false)? {
                    crate::totp::Second::Ok => {}
                    crate::totp::Second::Wrong => {
                        audit(c, "admin.login_failed", "wrong code");
                        return Ok(LoginOutcome::WrongCode);
                    }
                    crate::totp::Second::Locked => {
                        return Ok(LoginOutcome::Locked(crate::totp::locked_message(
                            c,
                            crate::util::now_unix(),
                        )?))
                    }
                    // Only protected actions can spend a code; sign-in treats
                    // a used code as wrong.
                    crate::totp::Second::Spent => {
                        audit(c, "admin.login_failed", "wrong code");
                        return Ok(LoginOutcome::WrongCode);
                    }
                }
            }
            let s = aa::create_session(c)?;
            audit(c, "admin.login", "signed in");
            Ok(LoginOutcome::Session(s))
        })
        .await?;
    let s = match outcome {
        LoginOutcome::Session(s) => s,
        LoginOutcome::NeedCode {
            passkey,
            passkey_domain_moved,
        } => {
            return Ok((
                StatusCode::OK,
                Json(json!({
                    "code_required": true,
                    "passkey": passkey,
                    "passkey_domain_moved": passkey_domain_moved,
                })),
            )
                .into_response())
        }
        LoginOutcome::WrongCode => {
            return Err(AppError::BadRequest(
                "That code isn't right. Check your authenticator app and try again, or use a recovery code.".into(),
            ))
        }
        LoginOutcome::Locked(message) => return Err(AppError::BadRequest(message)),
        LoginOutcome::Denied => return Err(AppError::Unauthorized),
    };
    let body = Json(json!({ "authenticated": true, "csrf": s.csrf }));
    Ok(with_cookie(
        (StatusCode::OK, body).into_response(),
        &aa::set_cookie_value(&s.token, secure(&state)),
    ))
}

/// `POST /admin/login/passkey` — finish a sign-in whose password was right, with a
/// passkey instead of a code. The challenge only exists because the password was
/// right (see `login`), is single use, and expires after two minutes.
pub async fn login_passkey(
    State(state): State<AppState>,
    Json(answer): Json<crate::routes::passkeys::AssertionBody>,
) -> Result<Response, AppError> {
    crate::routes::passkeys::check_answer(
        &state,
        crate::passkey::Purpose::SignIn,
        crate::routes::passkeys::LOGIN_BINDING,
        false,
        answer,
    )
    .await?;
    let s = state
        .db
        .call(|c| {
            let s = aa::create_session(c)?;
            audit(c, "admin.login", "signed in with a passkey");
            Ok(s)
        })
        .await?;
    let body = Json(json!({ "authenticated": true, "csrf": s.csrf }));
    Ok(with_cookie(
        (StatusCode::OK, body).into_response(),
        &aa::set_cookie_value(&s.token, secure(&state)),
    ))
}

/// `POST /admin/login/passkey/begin` — start a one-tap passkey sign-in without a
/// password. Only works when passkey-first mode is turned on. Issues a challenge
/// requiring user verification (fingerprint, face, or device PIN).
pub async fn login_passkey_begin(
    State(state): State<AppState>,
    headers: HeaderMap,
    extensions: axum::http::Extensions,
) -> Result<Json<serde_json::Value>, AppError> {
    let rp = crate::routes::passkeys::rp_for_request(&state, &headers)?;
    let (ids, passkey_domain_moved) = state
        .db
        .call(move |c| {
            if !crate::passkey::is_passkey_first(c)? {
                return Err(AppError::BadRequest(
                    "Passkey-only sign-in is not turned on.".into(),
                ));
            }
            let keys = crate::passkey::list(c)?;
            if keys.is_empty() {
                return Err(AppError::BadRequest("No passkeys are set up.".into()));
            }
            let od = crate::own_domain::load(c)?;
            let moved = passkey_needs_new_domain(&od, &rp.id, &keys);
            let ids = keys
                .into_iter()
                .map(|p| p.credential_id)
                .collect::<Vec<_>>();
            Ok((ids, moved))
        })
        .await?;
    let rp = crate::routes::passkeys::rp_for_request(&state, &headers)?;
    let ip = crate::ratelimit::client_ip(&headers, &extensions, state.config.trust_proxy_headers);
    let challenge = crate::passkey::challenges().issue_for_client(
        crate::passkey::Purpose::PasswordlessSignIn,
        crate::routes::passkeys::LOGIN_BINDING,
        Some(&ip),
        crate::util::now_unix(),
    );
    Ok(Json(json!({
        "options": crate::passkey::assertion_options_with_uv(&rp, &challenge, &ids, true),
        "passkey_domain_moved": passkey_domain_moved,
    })))
}

/// `POST /admin/login/passkey/finish` — finish a one-tap passkey sign-in. Requires
/// passkey-first mode to be on and User Verification (`UV`) in the authenticator data.
pub async fn login_passkey_finish(
    State(state): State<AppState>,
    Json(answer): Json<crate::routes::passkeys::AssertionBody>,
) -> Result<Response, AppError> {
    let on = state
        .db
        .call(|c| crate::passkey::is_passkey_first(c))
        .await?;
    if !on {
        return Err(AppError::BadRequest(
            "Passkey-only sign-in is not turned on.".into(),
        ));
    }
    crate::routes::passkeys::check_answer(
        &state,
        crate::passkey::Purpose::PasswordlessSignIn,
        crate::routes::passkeys::LOGIN_BINDING,
        true,
        answer,
    )
    .await?;
    let s = state
        .db
        .call(|c| {
            let s = aa::create_session(c)?;
            audit(c, "admin.login", "signed in with a passkey (passkey-only)");
            Ok(s)
        })
        .await?;
    let body = Json(json!({ "authenticated": true, "csrf": s.csrf }));
    Ok(with_cookie(
        (StatusCode::OK, body).into_response(),
        &aa::set_cookie_value(&s.token, secure(&state)),
    ))
}

/// Verify a pre-extracted session token and CSRF header value; returns the session token.
pub(crate) async fn require_session_parts(
    state: &AppState,
    token: Option<String>,
    supplied_csrf: &str,
) -> Result<String, AppError> {
    let token = token.ok_or(AppError::Unauthorized)?;
    let t2 = token.clone();
    let csrf = state
        .db
        .call(move |c| aa::lookup_session(c, &t2))
        .await?
        .ok_or(AppError::Unauthorized)?;
    if !crate::auth::ct_eq(&csrf, supplied_csrf) {
        return Err(AppError::Unauthorized);
    }
    Ok(token)
}

/// Require a live session AND the CSRF header; returns the session token.
pub(crate) async fn require_session(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<String, AppError> {
    let token = aa::token_from_headers(headers, secure(state));
    let supplied = headers
        .get(aa::CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    require_session_parts(state, token, supplied).await
}

/// Verified owner session extractor. Reuses the `VerifiedSession` stamped by
/// `signed_in_only` or the `LookedUpSession` stamped by `tag_brake_session`
/// (verifying CSRF in memory) before falling back to a SQLite lookup, so
/// middleware-guarded routes never execute two `admin_sessions` queries.
pub struct AdminSession {
    pub(crate) token: String,
}

impl axum::extract::FromRequestParts<AppState> for AdminSession {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(verified) = parts.extensions.get::<crate::auth::VerifiedSession>() {
            return Ok(Self {
                token: verified.0.clone(),
            });
        }
        let supplied = parts
            .headers
            .get(aa::CSRF_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if let Some(looked) = parts.extensions.get::<crate::routes::LookedUpSession>() {
            return if crate::auth::ct_eq(&looked.csrf, supplied) {
                Ok(Self {
                    token: looked.token.clone(),
                })
            } else {
                Err(AppError::Unauthorized)
            };
        }
        let token = aa::token_from_headers(&parts.headers, secure(state));
        let token = require_session_parts(state, token, supplied).await?;
        Ok(Self { token })
    }
}

/// `POST /admin/logout`
pub async fn logout(
    State(state): State<AppState>,
    session: AdminSession,
) -> Result<Response, AppError> {
    let token = session.token;
    state
        .db
        .call(move |c| {
            aa::delete_session(c, &token)?;
            audit(c, "admin.logout", "signed out");
            Ok(())
        })
        .await?;
    Ok(with_cookie(
        (StatusCode::OK, Json(json!({ "authenticated": false }))).into_response(),
        &aa::clear_cookie_value(secure(&state)),
    ))
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current: String,
    pub new: String,
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/password` — change the password (signs every session out).
pub async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Response, AppError> {
    require_session(&state, &headers).await?;
    aa::validate_password(&req.new)?;
    let iters = state.config.password_hash_iterations;
    let current = req.current;
    let new = zeroize::Zeroizing::new(req.new);
    if current.len() > 1024 {
        return Err(AppError::BadRequest(
            "That is not your current password.".into(),
        ));
    }
    // The slow hash check runs outside the database lock, like sign-in does.
    let stored = state.db.call(|c| aa::stored_hash(c)).await?;
    let pw_ok = aa::verify_login_slow(stored, current).await?;
    if !pw_ok {
        // 400, not 401: a mistyped password must not look like "signed out".
        return Err(AppError::BadRequest(
            "That is not your current password.".into(),
        ));
    }
    check_second_step(&state, &headers, req.code).await?;
    let new_hash = aa::hash_password_slow(new, iters).await?;
    state
        .db
        .call(move |c| {
            aa::store_password_hash(c, &new_hash)?;
            audit(c, "admin.password_changed", "password changed");
            Ok(())
        })
        .await?;
    crate::passkey::challenges().clear_purpose(crate::passkey::Purpose::SignIn);
    Ok(with_cookie(
        (StatusCode::OK, Json(json!({ "changed": true }))).into_response(),
        &aa::clear_cookie_value(secure(&state)),
    ))
}

/// True when the owner is signing in on their newly added/switched custom domain
/// and all saved passkeys were created before the switch (so WebAuthn passkeys
/// from the old address won't match the new RP ID until a new passkey is added).
fn passkey_needs_new_domain(
    od: &crate::own_domain::MoveState,
    rp_id: &str,
    keys: &[crate::passkey::StoredPasskey],
) -> bool {
    use crate::own_domain::Step;
    if keys.is_empty() {
        return false;
    }
    let Some(name) = od.name.as_deref() else {
        return false;
    };
    if !name.eq_ignore_ascii_case(rp_id) {
        return false;
    }
    match od.step {
        Step::Serving => true,
        Step::MainRequested | Step::Main | Step::RetireRequested | Step::Retired => {
            match od.switched_at {
                Some(ts) => keys.iter().all(|k| k.created_at < ts),
                None => true,
            }
        }
        Step::Idle | Step::Checked | Step::ServeRequested | Step::BackRequested => false,
    }
}

#[cfg(test)]
mod passkey_domain_tests {
    use super::passkey_needs_new_domain;
    use crate::own_domain::{MoveState, Step};
    use crate::passkey::StoredPasskey;

    fn key(created_at: i64) -> StoredPasskey {
        StoredPasskey {
            id: 1,
            credential_id: "cred".into(),
            public_key: vec![0; 65],
            sign_count: 0,
            name: "Laptop".into(),
            backup_eligible: true,
            backed_up: true,
            created_at,
            last_used_at: None,
        }
    }

    #[test]
    fn reminds_only_on_new_domain_until_new_passkey_is_added() {
        let moved = MoveState {
            step: Step::Main,
            name: Some("pay.myshop.com".into()),
            switched_at: Some(2_000),
            ..Default::default()
        };
        // Old passkey created before switch on new domain -> remind.
        assert!(passkey_needs_new_domain(
            &moved,
            "pay.myshop.com",
            &[key(1_000)]
        ));
        // Case-insensitive host match -> remind.
        assert!(passkey_needs_new_domain(
            &moved,
            "PAY.MYSHOP.COM",
            &[key(1_000)]
        ));
        // Signing in on the old backup sslip.io domain -> old passkeys still work.
        assert!(!passkey_needs_new_domain(
            &moved,
            "203-0-113-7.sslip.io",
            &[key(1_000)]
        ));
        // Once a new passkey is created after switched_at -> stop reminding.
        assert!(!passkey_needs_new_domain(
            &moved,
            "pay.myshop.com",
            &[key(1_000), key(2_050)]
        ));
        // No passkeys at all -> nothing to remind about.
        assert!(!passkey_needs_new_domain(&moved, "pay.myshop.com", &[]));
        // Idle state -> no reminder.
        assert!(!passkey_needs_new_domain(
            &MoveState::default(),
            "pay.myshop.com",
            &[key(1_000)]
        ));
    }
}
