mod widget;

use serde::{Deserialize, Serialize};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use wox_plugin::{
    export_wox_plugin, Context, DeleteCacheOption, GetWidgetSnapshotsOption,
    GetWidgetSnapshotsResult, HttpFetchOption, InitParams, LogLevel, OpenUrlOption, PlainQuery,
    PluginResult, Query, QueryResponse, QueryResult, QueryResultAction, QueryResultRestore,
    QueryResultTail, ReadCacheOption, RestoreQueryResultRequest, RunWidgetActionOption,
    RunWidgetActionResult, SetSettingOption, ShowToastMsgOption, WoxApi, WoxImage, WoxPlugin,
    WriteCacheOption,
};

const STRAVA_API_BASE: &str = "https://www.strava.com/api/v3";
const STRAVA_WORKER_URL: &str = "https://strava.qlf.workers.dev";
const STRAVA_WOX_DEEPLINK_BASE: &str = "wox://plugin/c6f8712d-18a5-46f2-92e1-603964f4dd00";
const ACTIVITY_CACHE_KEY: &str = "strava_activities";
const ACTIVITY_CACHE_TTL_SECS: u64 = 120;

const OPEN_ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="var(--wox-theme-icon-color)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M14 5h5v5M19 5l-9 9"/><path d="M13 7H6a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h9a2 2 0 0 0 2-2v-7"/></svg>"#;
const LOGOUT_ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="var(--wox-theme-icon-color)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><path d="m16 17 5-5-5-5M21 12H9"/></svg>"#;

#[derive(Debug, Clone, Default)]
struct StravaSettings {
    refresh_token: String,
    access_token: String,
    access_token_expires_at: i64,
    max_results: usize,
    distance_unit: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct StravaActivity {
    id: Option<i64>,
    name: String,
    sport_type: String,
    #[serde(rename = "type")]
    activity_type: String,
    start_date_local: String,
    distance: f64,
    elapsed_time: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct TokenPayload {
    access_token: String,
    refresh_token: String,
    expires_at: i64,
    expires_in: i64,
    message: String,
    errors: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ActivityCache {
    fetched_at_secs: u64,
    activities: Vec<StravaActivity>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn plugin_icon() -> WoxImage {
    WoxImage::relative_path("images/app.svg")
}

fn translate_or(ctx: &Context, api: &WoxApi, key: &str, fallback: &str) -> String {
    let v = api.get_translation(ctx, key);
    if v.is_empty() || v == key {
        fallback.to_string()
    } else {
        v
    }
}

fn toast(ctx: &Context, api: &WoxApi, key: &str, fallback: &str) {
    let msg = translate_or(ctx, api, key, fallback);
    let _ = api.show_toast_msg(ctx, ShowToastMsgOption::new(msg));
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn base64url_encode_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = if i + 1 < bytes.len() {
            bytes[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < bytes.len() {
            bytes[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        }
        i += 3;
    }
    out
}

fn random_hex_nonce() -> String {
    let a = RandomState::new().build_hasher().finish();
    let b = RandomState::new().build_hasher().finish();
    format!("{a:016x}{b:016x}")
}

fn build_state_payload(deeplink_base: &str, nonce: &str) -> String {
    let raw = serde_json::json!({
        "nonce": nonce,
        "deeplink": deeplink_base,
    })
    .to_string();
    base64url_encode_no_pad(raw.as_bytes())
}

fn build_worker_authorize_url(worker_base: &str, state: &str) -> String {
    let base = worker_base.trim_end_matches('/');
    format!(
        "{base}/authorize?state={}&scope={}",
        url_encode(state),
        url_encode("activity:read_all,activity:write")
    )
}

fn format_distance(meters: f64, unit: &str) -> String {
    if meters <= 0.0 {
        return String::new();
    }
    if unit == "mi" {
        format!("{:.2} mi", meters / 1609.34)
    } else {
        format!("{:.2} km", meters / 1000.0)
    }
}

fn format_duration(seconds: i64) -> String {
    if seconds <= 0 {
        return String::new();
    }
    let hours = seconds / 3600;
    let remainder = seconds % 3600;
    let minutes = remainder / 60;
    let secs = remainder % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

fn format_date(iso_text: &str) -> String {
    let trimmed = iso_text.trim();
    if trimmed.len() >= 10 && trimmed.as_bytes().get(4) == Some(&b'-') {
        return trimmed[..10].to_string();
    }
    trimmed.to_string()
}

fn load_settings(ctx: &Context, api: &WoxApi) -> StravaSettings {
    let refresh_token = api.get_setting(ctx, "refresh_token").trim().to_string();
    let access_token = api.get_setting(ctx, "access_token").trim().to_string();
    let access_token_expires_at = api
        .get_setting(ctx, "access_token_expires_at")
        .trim()
        .parse::<i64>()
        .unwrap_or(0);
    let max_results = api
        .get_setting(ctx, "max_results")
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(30);
    let unit_raw = api.get_setting(ctx, "distance_unit").trim().to_lowercase();
    let distance_unit = if unit_raw == "mi" {
        "mi".to_string()
    } else {
        "km".to_string()
    };
    StravaSettings {
        refresh_token,
        access_token,
        access_token_expires_at,
        max_results,
        distance_unit,
    }
}

fn persist_tokens(ctx: &Context, api: &WoxApi, access_token: &str, refresh_token: &str, expires_at: i64) {
    if !access_token.is_empty() {
        let _ = api.set_setting(ctx, SetSettingOption::new("access_token", access_token));
    }
    if !refresh_token.is_empty() {
        let _ = api.set_setting(ctx, SetSettingOption::new("refresh_token", refresh_token));
    }
    if expires_at > 0 {
        let _ = api.set_setting(
            ctx,
            SetSettingOption::new("access_token_expires_at", expires_at.to_string()),
        );
    }
}

fn refresh_access_token(ctx: &Context, api: &WoxApi, refresh_token: &str) -> Result<TokenPayload, String> {
    let url = format!("{}/refresh", STRAVA_WORKER_URL.trim_end_matches('/'));
    let body = format!("refresh_token={}", url_encode(refresh_token));
    let resp = api.http_fetch(
        ctx,
        HttpFetchOption::new(url)
            .method("POST")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .timeout_ms(20_000),
    );
    if !resp.success {
        return Err(if resp.err_msg.is_empty() {
            "Strava token refresh failed".to_string()
        } else {
            resp.err_msg
        });
    }
    if !(200..300).contains(&resp.status_code) {
        return Err(if resp.body.is_empty() {
            format!("HTTP error {}", resp.status_code)
        } else {
            resp.body
        });
    }
    let payload: TokenPayload = serde_json::from_str(&resp.body)
        .map_err(|e| format!("Unexpected Strava OAuth response: {e}"))?;
    if !payload.message.is_empty() && !payload.errors.is_null() {
        return Err(payload.message);
    }
    if payload.access_token.is_empty() {
        return Err("Strava OAuth response missing access_token".to_string());
    }
    Ok(payload)
}

fn ensure_access_token(ctx: &Context, api: &WoxApi, settings: &StravaSettings) -> Result<String, String> {
    if settings.refresh_token.is_empty() {
        return Err("No refresh token. Connect to Strava first.".to_string());
    }
    let now = now_secs() as i64;
    if !settings.access_token.is_empty() && settings.access_token_expires_at > now + 60 {
        return Ok(settings.access_token.clone());
    }
    let refreshed = refresh_access_token(ctx, api, &settings.refresh_token)?;
    let expires_at = if refreshed.expires_at > 0 {
        refreshed.expires_at
    } else if refreshed.expires_in > 0 {
        now + refreshed.expires_in
    } else {
        0
    };
    persist_tokens(
        ctx,
        api,
        &refreshed.access_token,
        &refreshed.refresh_token,
        expires_at,
    );
    Ok(refreshed.access_token)
}

fn fetch_activities(
    ctx: &Context,
    api: &WoxApi,
    access_token: &str,
    max_results: usize,
) -> Result<Vec<StravaActivity>, String> {
    let per_page = max_results.min(200);
    let mut activities = Vec::new();
    let mut page = 1usize;

    while activities.len() < max_results {
        if ctx.is_canceled() {
            return Ok(activities);
        }
        let url = format!("{STRAVA_API_BASE}/athlete/activities?per_page={per_page}&page={page}");
        let resp = api.http_fetch(
            ctx,
            HttpFetchOption::new(url)
                .header("Authorization", format!("Bearer {access_token}"))
                .timeout_ms(20_000),
        );
        if !resp.success {
            return Err(if resp.err_msg.is_empty() {
                "Failed to fetch Strava activities".to_string()
            } else {
                resp.err_msg
            });
        }
        if !(200..300).contains(&resp.status_code) {
            return Err(if resp.body.is_empty() {
                format!("HTTP error {}", resp.status_code)
            } else {
                resp.body
            });
        }
        let batch: Vec<StravaActivity> = serde_json::from_str(&resp.body)
            .map_err(|e| format!("Unexpected response from Strava activities endpoint: {e}"))?;
        let count = batch.len();
        if count == 0 {
            break;
        }
        activities.extend(batch);
        if count < per_page {
            break;
        }
        page += 1;
    }

    activities.truncate(max_results);
    Ok(activities)
}

fn filter_activities(activities: &[StravaActivity], search_term: &str) -> Vec<StravaActivity> {
    let needle = search_term.trim().to_lowercase();
    if needle.is_empty() {
        return activities.to_vec();
    }
    activities
        .iter()
        .filter(|a| {
            a.name.to_lowercase().contains(&needle)
                || a.sport_type.to_lowercase().contains(&needle)
                || a.activity_type.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

fn start_connect_flow(ctx: &Context, api: &WoxApi) -> bool {
    let state_payload = build_state_payload(STRAVA_WOX_DEEPLINK_BASE, &random_hex_nonce());
    let _ = api.set_setting(ctx, SetSettingOption::new("oauth_state", &state_payload));
    let authorize_url = build_worker_authorize_url(STRAVA_WORKER_URL, &state_payload);
    let res = api.open_url(ctx, OpenUrlOption::new(authorize_url));
    if res.success {
        toast(
            ctx,
            api,
            "notify_browser_opened",
            "Browser opened. Finish Strava authorization.",
        );
    } else {
        api.log(
            ctx,
            LogLevel::Error,
            format!("Failed to open Strava auth URL: {}", res.err_msg),
        );
        toast(
            ctx,
            api,
            "notify_auth_failed",
            "Strava authorization failed.",
        );
    }
    res.success
}

fn connect_action(ctx: &Context, api: &WoxApi) -> QueryResultAction {
    api.action(ctx, "i18n:action_connect", |act_ctx, act_api, _| {
        let _ = start_connect_flow(act_ctx, act_api);
    })
    .with_icon(WoxImage::svg(OPEN_ICON_SVG))
    .with_default(true)
    .with_prevent_hide(true)
}

fn build_activity_result(
    ctx: &Context,
    api: &WoxApi,
    activity: &StravaActivity,
    distance_unit: &str,
) -> QueryResult {
    let name = if activity.name.is_empty() {
        "Untitled Activity"
    } else {
        activity.name.as_str()
    };
    let sport_type = if !activity.sport_type.is_empty() {
        activity.sport_type.as_str()
    } else if !activity.activity_type.is_empty() {
        activity.activity_type.as_str()
    } else {
        "Workout"
    };
    let date_text = format_date(&activity.start_date_local);
    let distance_text = format_distance(activity.distance, distance_unit);
    let duration_text = format_duration(activity.elapsed_time);

    let subtitle = [sport_type, date_text.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");

    let mut tails = Vec::new();
    if !distance_text.is_empty() {
        tails.push(QueryResultTail::text(distance_text));
    }
    if !duration_text.is_empty() {
        tails.push(QueryResultTail::text(duration_text));
    }

    let url = activity
        .id
        .map(|id| format!("https://www.strava.com/activities/{id}"))
        .unwrap_or_default();
    let url_clone = url.clone();
    let open_action = api
        .action(ctx, "i18n:action_open_browser", move |act_ctx, act_api, _| {
            if url_clone.is_empty() {
                toast(act_ctx, act_api, "notify_no_url", "No URL found for activity.");
                return;
            }
            let res = act_api.open_url(act_ctx, OpenUrlOption::new(&url_clone));
            if !res.success {
                act_api.log(
                    act_ctx,
                    LogLevel::Error,
                    format!("Failed to open Strava activity URL: {}", res.err_msg),
                );
            }
        })
        .with_icon(WoxImage::svg(OPEN_ICON_SVG))
        .with_default(true);

    let mut result = QueryResult::new(name)
        .with_subtitle(subtitle)
        .with_icon(plugin_icon())
        .with_tails(tails)
        .with_actions(vec![open_action]);

    if let Some(id) = activity.id {
        let restore_data = HashMap::from([
            ("id".to_string(), id.to_string()),
            ("url".to_string(), url),
        ]);
        result = result
            .with_identity_key(format!("strava:activity:{id}"))
            .with_restore(QueryResultRestore::new().with_data(restore_data));
    }

    result
}

#[derive(Default)]
pub struct StravaPlugin {
    cache: Arc<Mutex<Option<ActivityCache>>>,
}

impl StravaPlugin {
    fn get_activities_for_widget(
        &self,
        ctx: &Context,
        api: &WoxApi,
        settings: &StravaSettings,
        force_refresh: bool,
    ) -> Result<(Vec<StravaActivity>, u64), String> {
        let now = now_secs();
        if !force_refresh {
            if let Ok(guard) = self.cache.lock() {
                if let Some(cached) = guard.as_ref() {
                    if !cached.activities.is_empty()
                        && now.saturating_sub(cached.fetched_at_secs) < ACTIVITY_CACHE_TTL_SECS
                    {
                        return Ok((cached.activities.clone(), cached.fetched_at_secs));
                    }
                }
            }

            // Check machine-local disk cache on cold start.
            let disk = api.read_cache(ctx, ReadCacheOption::new(ACTIVITY_CACHE_KEY));
            if disk.success && disk.found {
                if let Ok(cached) = serde_json::from_str::<ActivityCache>(&disk.data) {
                    if !cached.activities.is_empty()
                        && now.saturating_sub(cached.fetched_at_secs) < ACTIVITY_CACHE_TTL_SECS
                    {
                        if let Ok(mut guard) = self.cache.lock() {
                            *guard = Some(cached.clone());
                        }
                        return Ok((cached.activities, cached.fetched_at_secs));
                    }
                }
            }
        }

        let token = ensure_access_token(ctx, api, settings)?;
        let activities = fetch_activities(ctx, api, &token, settings.max_results)?;
        let fetched_at_secs = now_secs();
        let entry = ActivityCache {
            fetched_at_secs,
            activities: activities.clone(),
        };
        if let Ok(serialized) = serde_json::to_string(&entry) {
            let _ = api.write_cache(ctx, WriteCacheOption::new(ACTIVITY_CACHE_KEY, serialized));
        }
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some(entry);
        }
        Ok((activities, fetched_at_secs))
    }

    fn get_activities_cached(
        &self,
        ctx: &Context,
        api: &WoxApi,
        settings: &StravaSettings,
    ) -> Result<Vec<StravaActivity>, String> {
        self.get_activities_for_widget(ctx, api, settings, false)
            .map(|(activities, _)| activities)
    }
}

impl WoxPlugin for StravaPlugin {
    fn init(&mut self, ctx: &Context, api: &WoxApi, _params: InitParams) -> PluginResult<()> {
        let cache = Arc::clone(&self.cache);
        api.on_deep_link(
            ctx,
            Box::new(move |dl_ctx, dl_api, params| {
                dl_api.log(
                    dl_ctx,
                    LogLevel::Info,
                    "Handling Strava OAuth deep link",
                );
                if let Some(err) = params.get("error").filter(|s| !s.is_empty()) {
                    toast(
                        dl_ctx,
                        dl_api,
                        "notify_auth_failed",
                        "Strava authorization failed.",
                    );
                    dl_api.log(
                        dl_ctx,
                        LogLevel::Error,
                        format!("Strava authorization failed: {err}"),
                    );
                    return;
                }

                let state = params.get("state").map(String::as_str).unwrap_or("");
                if state.is_empty() {
                    toast(
                        dl_ctx,
                        dl_api,
                        "notify_missing_state",
                        "Missing state in deep link.",
                    );
                    return;
                }

                let saved_state = dl_api.get_setting(dl_ctx, "oauth_state");
                if saved_state.is_empty() || saved_state != state {
                    toast(
                        dl_ctx,
                        dl_api,
                        "notify_state_mismatch",
                        "Strava authorization state mismatch.",
                    );
                    return;
                }

                let access_token = params.get("access_token").map(String::as_str).unwrap_or("");
                let refresh_token = params.get("refresh_token").map(String::as_str).unwrap_or("");
                if access_token.is_empty() || refresh_token.is_empty() {
                    toast(
                        dl_ctx,
                        dl_api,
                        "notify_missing_token",
                        "Missing token payload in deep link.",
                    );
                    return;
                }

                let expires_at = params
                    .get("expires_at")
                    .and_then(|v| v.parse::<i64>().ok())
                    .or_else(|| {
                        params
                            .get("expires_in")
                            .and_then(|v| v.parse::<i64>().ok())
                            .map(|secs| now_secs() as i64 + secs)
                    })
                    .unwrap_or(0);

                persist_tokens(dl_ctx, dl_api, access_token, refresh_token, expires_at);
                let _ = dl_api.set_setting(dl_ctx, SetSettingOption::new("oauth_state", ""));
                if let Ok(mut guard) = cache.lock() {
                    *guard = None;
                }
                let _ = dl_api.delete_cache(dl_ctx, DeleteCacheOption::new(ACTIVITY_CACHE_KEY));
                toast(
                    dl_ctx,
                    dl_api,
                    "notify_auth_success",
                    "Strava authorization successful.",
                );
                dl_api.show_app(dl_ctx);
                dl_api.change_query(dl_ctx, PlainQuery::input("strava "));
            }),
        );
        Ok(())
    }

    fn query(&mut self, ctx: &Context, api: &WoxApi, query: Query) -> PluginResult<QueryResponse> {
        if query.command == "login" {
            let result = QueryResult::new("i18n:connect_title")
                .with_subtitle("i18n:connect_subtitle_login")
                .with_icon(plugin_icon())
                .with_actions(vec![connect_action(ctx, api)]);
            return Ok(QueryResponse::from_results(vec![result]));
        }

        if query.command == "logout" {
            let cache = Arc::clone(&self.cache);
            let logout_action = api
                .action(ctx, "i18n:action_logout", move |act_ctx, act_api, _| {
                    let _ = act_api.set_setting(act_ctx, SetSettingOption::new("access_token", ""));
                    let _ =
                        act_api.set_setting(act_ctx, SetSettingOption::new("refresh_token", ""));
                    let _ = act_api.set_setting(
                        act_ctx,
                        SetSettingOption::new("access_token_expires_at", "0"),
                    );
                    let _ = act_api.set_setting(act_ctx, SetSettingOption::new("oauth_state", ""));
                    if let Ok(mut guard) = cache.lock() {
                        *guard = None;
                    }
                    let _ = act_api.delete_cache(act_ctx, DeleteCacheOption::new(ACTIVITY_CACHE_KEY));
                    toast(
                        act_ctx,
                        act_api,
                        "notify_tokens_cleared",
                        "Strava tokens cleared.",
                    );
                })
                .with_icon(WoxImage::svg(LOGOUT_ICON_SVG))
                .with_default(true)
                .with_prevent_hide(true);

            let result = QueryResult::new("i18n:logout_title")
                .with_subtitle("i18n:logout_subtitle")
                .with_icon(plugin_icon())
                .with_actions(vec![logout_action]);
            return Ok(QueryResponse::from_results(vec![result]));
        }

        let settings = load_settings(ctx, api);
        if settings.refresh_token.is_empty() {
            let result = QueryResult::new("i18n:unauthorized_title")
                .with_subtitle("i18n:unauthorized_subtitle")
                .with_icon(plugin_icon())
                .with_actions(vec![connect_action(ctx, api)]);
            return Ok(QueryResponse::from_results(vec![result]));
        }

        let activities = match self.get_activities_cached(ctx, api, &settings) {
            Ok(list) => list,
            Err(err) => {
                api.log(
                    ctx,
                    LogLevel::Error,
                    format!("Failed to load Strava activities: {err}"),
                );
                let result = QueryResult::new("i18n:load_failed_title")
                    .with_subtitle("i18n:load_failed_subtitle")
                    .with_icon(plugin_icon())
                    .with_actions(vec![connect_action(ctx, api)]);
                return Ok(QueryResponse::from_results(vec![result]));
            }
        };

        let filtered = filter_activities(&activities, &query.search);
        if filtered.is_empty() {
            let result = QueryResult::new("i18n:no_activities_title")
                .with_subtitle("i18n:no_activities_subtitle")
                .with_icon(plugin_icon())
                .with_actions(vec![connect_action(ctx, api)]);
            return Ok(QueryResponse::from_results(vec![result]));
        }

        let results: Vec<QueryResult> = filtered
            .iter()
            .map(|a| build_activity_result(ctx, api, a, &settings.distance_unit))
            .collect();
        Ok(QueryResponse::from_results(results))
    }

    fn restore_query_result(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        request: RestoreQueryResultRequest,
    ) -> PluginResult<Option<QueryResult>> {
        let url = request
            .data
            .get("url")
            .cloned()
            .filter(|u| !u.is_empty())
            .or_else(|| {
                request
                    .data
                    .get("id")
                    .or_else(|| request.identity_key.strip_prefix("strava:activity:").map(|_| &request.identity_key))
                    .and_then(|raw| {
                        let id = raw.strip_prefix("strava:activity:").unwrap_or(raw);
                        if id.is_empty() {
                            None
                        } else {
                            Some(format!("https://www.strava.com/activities/{id}"))
                        }
                    })
            });
        let Some(url) = url else {
            return Ok(None);
        };
        let url_clone = url.clone();
        let open_action = api
            .action(ctx, "i18n:action_open_browser", move |act_ctx, act_api, _| {
                let _ = act_api.open_url(act_ctx, OpenUrlOption::new(&url_clone));
            })
            .with_icon(WoxImage::svg(OPEN_ICON_SVG))
            .with_default(true);

        Ok(Some(
            QueryResult::new(request.title)
                .with_subtitle(request.sub_title)
                .with_icon(plugin_icon())
                .with_identity_key(request.identity_key)
                .with_restore(QueryResultRestore::new().with_data(request.data))
                .with_actions(vec![open_action]),
        ))
    }

    fn get_widget_snapshots(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        option: GetWidgetSnapshotsOption,
    ) -> PluginResult<GetWidgetSnapshotsResult> {
        widget::snapshots(self, ctx, api, option)
    }

    fn run_widget_action(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        option: RunWidgetActionOption,
    ) -> PluginResult<RunWidgetActionResult> {
        widget::widget_action(ctx, api, option)
    }
}

export_wox_plugin!(StravaPlugin);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_distance_duration_and_date() {
        assert_eq!(format_distance(10_500.0, "km"), "10.50 km");
        assert_eq!(format_distance(1609.34, "mi"), "1.00 mi");
        assert_eq!(format_distance(0.0, "km"), "");
        assert_eq!(format_duration(3725), "1:02:05");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_date("2026-05-10T07:30:00Z"), "2026-05-10");
    }

    #[test]
    fn builds_state_and_authorize_url() {
        let state = build_state_payload(STRAVA_WOX_DEEPLINK_BASE, "abc123");
        assert!(!state.contains('='));
        assert!(!state.contains('+'));
        assert!(!state.contains('/'));
        let url = build_worker_authorize_url(STRAVA_WORKER_URL, &state);
        assert!(url.starts_with("https://strava.qlf.workers.dev/authorize?state="));
        assert!(url.contains("scope=activity%3Aread_all%2Cactivity%3Awrite"));
    }

    #[test]
    fn filters_activities_case_insensitively() {
        let list = vec![
            StravaActivity {
                id: Some(1),
                name: "Morning Run".to_string(),
                sport_type: "Run".to_string(),
                ..Default::default()
            },
            StravaActivity {
                id: Some(2),
                name: "Evening Ride".to_string(),
                sport_type: "Ride".to_string(),
                ..Default::default()
            },
        ];
        let matched = filter_activities(&list, "run");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, Some(1));
    }
}
