use crate::{
    format_date, format_distance, format_duration, load_settings, now_secs, start_connect_flow,
    translate_or, StravaActivity, StravaPlugin,
};
use wox_plugin::{
    Context, GetWidgetSnapshotsOption, GetWidgetSnapshotsResult, LogLevel, OpenUrlOption,
    PluginResult, RunWidgetActionOption, RunWidgetActionResult, WidgetAction, WidgetEmptyState,
    WidgetItem, WidgetMetric, WidgetReason, WidgetSnapshot, WoxApi,
};

pub const ACTIVITY_STATS_WIDGET_ID: &str = "activity-stats";
pub const RECENT_ACTIVITIES_WIDGET_ID: &str = "recent-activities";
const MAX_ITEMS: usize = 12;
const STRAVA_TRAINING_URL: &str = "https://www.strava.com/athlete/training";

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Parses an ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS...`) into approximate Unix seconds
/// for rolling 7-day / 30-day window comparisons.
fn parse_iso_unix_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 10 || s.as_bytes().get(4) != Some(&b'-') || s.as_bytes().get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut secs = days_from_civil(year, month, day) * 86_400;
    if s.len() >= 19 {
        if let (Ok(h), Ok(m), Ok(sec)) = (
            s[11..13].parse::<i64>(),
            s[14..16].parse::<i64>(),
            s[17..19].parse::<i64>(),
        ) {
            secs += h * 3600 + m * 60 + sec;
        }
    }
    Some(secs)
}

fn normalize_period_days(raw: Option<&str>) -> i64 {
    match raw.map(str::trim) {
        Some("30d") => 30,
        _ => 7,
    }
}

fn format_total_duration(total_secs: i64) -> String {
    let secs = total_secs.max(0);
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else {
        format!("{minutes}m")
    }
}

fn summarize_period(
    activities: &[StravaActivity],
    now_unix_secs: i64,
    period_days: i64,
    unit: &str,
) -> (String, &'static str, usize, i64) {
    let cutoff = now_unix_secs.saturating_sub(period_days * 86_400);
    let mut total_meters = 0.0_f64;
    let mut total_secs = 0_i64;
    let mut count = 0_usize;
    for activity in activities {
        let Some(ts) = parse_iso_unix_secs(&activity.start_date_local) else {
            continue;
        };
        if ts >= cutoff {
            count += 1;
            if activity.distance > 0.0 {
                total_meters += activity.distance;
            }
            if activity.elapsed_time > 0 {
                total_secs += activity.elapsed_time;
            }
        }
    }
    let (distance_val, unit_label) = if unit == "mi" {
        (format!("{:.1}", total_meters / 1609.34), "mi")
    } else {
        (format!("{:.1}", total_meters / 1000.0), "km")
    };
    (distance_val, unit_label, count, total_secs)
}

fn build_unauthorized_card(instance_id: String) -> WidgetSnapshot {
    WidgetSnapshot {
        instance_id,
        empty_state: Some(WidgetEmptyState {
            title: "i18n:unauthorized_title".into(),
            subtitle: Some("i18n:widget_connect_subtitle".into()),
            ..Default::default()
        }),
        actions: Some(vec![WidgetAction {
            id: "connect".into(),
            title: "i18n:action_connect".into(),
            toolbar_title: Some("i18n:action_connect".into()),
            search_aliases: Some(vec!["Connect to Strava".into()]),
        }]),
        card_action_ids: Some(vec!["connect".into()]),
        ..Default::default()
    }
}

fn build_stats_card(
    instance_id: String,
    activities: &[StravaActivity],
    now_unix_secs: i64,
    fetched_at_secs: u64,
    period_days: i64,
    distance_unit: &str,
) -> WidgetSnapshot {
    let (distance_val, unit_label, count, total_secs) =
        summarize_period(activities, now_unix_secs, period_days, distance_unit);
    let title_key = if period_days == 30 {
        "i18n:widget_period_30d"
    } else {
        "i18n:widget_period_7d"
    };
    let stats = vec![
        WidgetMetric {
            id: Some("distance".into()),
            label: Some("i18n:widget_metric_distance".into()),
            value: Some(distance_val),
            unit: Some(unit_label.into()),
            ..Default::default()
        },
        WidgetMetric {
            id: Some("workouts".into()),
            label: Some("i18n:widget_metric_workouts".into()),
            value: Some(count.to_string()),
            ..Default::default()
        },
        WidgetMetric {
            id: Some("time".into()),
            label: Some("i18n:widget_metric_time".into()),
            value: Some(format_total_duration(total_secs)),
            ..Default::default()
        },
    ];
    let actions = vec![WidgetAction {
        id: "open-training".into(),
        title: "i18n:widget_open_training".into(),
        toolbar_title: Some("i18n:action_open_browser".into()),
        search_aliases: Some(vec!["Open Strava Training".into()]),
    }];

    WidgetSnapshot {
        instance_id,
        title: Some(title_key.into()),
        title_icon: Some("relative:images/app.svg".into()),
        updated_at_ms: (fetched_at_secs > 0).then_some(fetched_at_secs as i64 * 1000),
        stats: Some(stats),
        actions: Some(actions),
        card_action_ids: Some(vec!["open-training".into()]),
        ..Default::default()
    }
}

fn build_recent_card(
    instance_id: String,
    activities: &[StravaActivity],
    distance_unit: &str,
    open_label: &str,
) -> WidgetSnapshot {
    let mut items = Vec::new();
    let mut actions = Vec::new();
    for (idx, activity) in activities.iter().take(MAX_ITEMS).enumerate() {
        let name = if activity.name.trim().is_empty() {
            "Untitled Activity"
        } else {
            activity.name.trim()
        };
        let sport = if !activity.sport_type.trim().is_empty() {
            activity.sport_type.trim()
        } else if !activity.activity_type.trim().is_empty() {
            activity.activity_type.trim()
        } else {
            "Workout"
        };
        let date = format_date(&activity.start_date_local);
        let subtitle = [sport, date.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let distance = format_distance(activity.distance, distance_unit);
        let duration = format_duration(activity.elapsed_time);
        let accessory = [distance, duration]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");

        let (item_id, action_id) = match activity.id {
            Some(id) => {
                let aid = format!("open/{id}");
                actions.push(WidgetAction {
                    id: aid.clone(),
                    title: open_label.replace("{title}", name),
                    toolbar_title: Some("i18n:action_open_browser".into()),
                    search_aliases: Some(vec![format!("Open {name}")]),
                });
                (id.to_string(), Some(aid))
            }
            None => (format!("activity-{idx}"), None),
        };

        items.push(WidgetItem {
            id: item_id,
            title: name.to_string(),
            subtitle: (!subtitle.is_empty()).then_some(subtitle),
            accessory: (!accessory.is_empty()).then_some(accessory),
            action_id,
            ..Default::default()
        });
    }

    WidgetSnapshot {
        instance_id,
        items: Some(items),
        actions: Some(actions),
        card_action_ids: Some(vec![]),
        empty_state: Some(WidgetEmptyState {
            title: "i18n:no_activities_title".into(),
            subtitle: Some("i18n:widget_no_activities_subtitle".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn resolve_activity_url(action_id: &str) -> Option<String> {
    if action_id == "open-training" {
        return Some(STRAVA_TRAINING_URL.to_string());
    }
    let id = action_id.strip_prefix("open/")?.trim();
    if id.is_empty() || id.parse::<i64>().is_err() {
        return None;
    }
    Some(format!("https://www.strava.com/activities/{id}"))
}

pub(crate) fn snapshots(
    plugin: &StravaPlugin,
    ctx: &Context,
    api: &WoxApi,
    option: GetWidgetSnapshotsOption,
) -> PluginResult<GetWidgetSnapshotsResult> {
    let manual = option.refresh_reason() == Some(WidgetReason::Manual);
    let requests: Vec<_> = option
        .instances
        .into_iter()
        .filter(|req| {
            req.widget_id == ACTIVITY_STATS_WIDGET_ID
                || req.widget_id == RECENT_ACTIVITIES_WIDGET_ID
        })
        .collect();
    if requests.is_empty() {
        return Ok(GetWidgetSnapshotsResult::default());
    }

    let settings = load_settings(ctx, api);
    if settings.refresh_token.is_empty() {
        return Ok(GetWidgetSnapshotsResult {
            snapshots: requests
                .into_iter()
                .map(|req| build_unauthorized_card(req.instance_id))
                .collect(),
        });
    }

    let (activities, fetched_at_secs) =
        match plugin.get_activities_for_widget(ctx, api, &settings, manual) {
            Ok(loaded) => loaded,
            Err(err) => {
                api.log(
                    ctx,
                    LogLevel::Error,
                    format!("Failed to load Strava widget activities: {err}"),
                );
                return Ok(GetWidgetSnapshotsResult {
                    snapshots: requests
                        .into_iter()
                        .map(|req| WidgetSnapshot {
                            instance_id: req.instance_id,
                            error: Some(err.clone()),
                            ..Default::default()
                        })
                        .collect(),
                });
            }
        };

    let now_unix = now_secs() as i64;
    let open_label = translate_or(ctx, api, "widget_open_activity", "Open {title}");

    let snapshots = requests
        .into_iter()
        .map(|req| {
            if req.widget_id == ACTIVITY_STATS_WIDGET_ID {
                let period_days =
                    normalize_period_days(req.settings.get("period").map(String::as_str));
                build_stats_card(
                    req.instance_id,
                    &activities,
                    now_unix,
                    fetched_at_secs,
                    period_days,
                    &settings.distance_unit,
                )
            } else {
                build_recent_card(
                    req.instance_id,
                    &activities,
                    &settings.distance_unit,
                    &open_label,
                )
            }
        })
        .collect();

    Ok(GetWidgetSnapshotsResult { snapshots })
}

pub(crate) fn widget_action(
    ctx: &Context,
    api: &WoxApi,
    option: RunWidgetActionOption,
) -> PluginResult<RunWidgetActionResult> {
    if option.widget_id != ACTIVITY_STATS_WIDGET_ID
        && option.widget_id != RECENT_ACTIVITIES_WIDGET_ID
    {
        return Ok(RunWidgetActionResult { success: false });
    }
    if option.action_id == "connect" {
        return Ok(RunWidgetActionResult {
            success: start_connect_flow(ctx, api),
        });
    }
    let Some(url) = resolve_activity_url(&option.action_id) else {
        return Ok(RunWidgetActionResult { success: false });
    };
    let res = api.open_url(ctx, OpenUrlOption::new(url));
    Ok(RunWidgetActionResult {
        success: res.success,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_activity(id: i64, name: &str, date: &str, meters: f64, secs: i64) -> StravaActivity {
        StravaActivity {
            id: Some(id),
            name: name.into(),
            sport_type: "Run".into(),
            activity_type: "Run".into(),
            start_date_local: date.into(),
            distance: meters,
            elapsed_time: secs,
        }
    }

    #[test]
    fn summarizes_7d_and_30d_periods_and_units() {
        let now = parse_iso_unix_secs("2026-05-20T12:00:00Z").unwrap();
        let list = vec![
            sample_activity(1, "Morning Run", "2026-05-19T07:00:00Z", 10_000.0, 3000),
            sample_activity(2, "Tempo", "2026-05-15T07:00:00Z", 5_500.0, 1800),
            sample_activity(3, "Long Run", "2026-05-01T07:00:00Z", 21_100.0, 7200),
            sample_activity(4, "Old Run", "2026-03-01T07:00:00Z", 12_000.0, 4000),
        ];

        let card_7d = build_stats_card("s1".into(), &list, now, now as u64, 7, "km");
        let stats_7d = card_7d.stats.unwrap();
        assert_eq!(stats_7d[0].value.as_deref(), Some("15.5"));
        assert_eq!(stats_7d[0].unit.as_deref(), Some("km"));
        assert_eq!(stats_7d[1].value.as_deref(), Some("2"));
        assert_eq!(stats_7d[2].value.as_deref(), Some("1h 20m"));

        let card_30d = build_stats_card("s2".into(), &list, now, now as u64, 30, "mi");
        let stats_30d = card_30d.stats.unwrap();
        assert_eq!(stats_30d[0].unit.as_deref(), Some("mi"));
        assert_eq!(stats_30d[1].value.as_deref(), Some("3"));
        assert_eq!(stats_30d[2].value.as_deref(), Some("3h 20m"));
    }

    #[test]
    fn builds_recent_card_and_validates_action_urls() {
        let list: Vec<StravaActivity> = (1..=15)
            .map(|i| sample_activity(i, &format!("Run {i}"), "2026-05-19T07:00:00Z", 5000.0, 1500))
            .collect();
        let card = build_recent_card("r1".into(), &list, "km", "Open {title}");
        let items = card.items.unwrap();
        let actions = card.actions.unwrap();
        assert_eq!(items.len(), MAX_ITEMS);
        assert_eq!(actions.len(), MAX_ITEMS);
        for item in &items {
            assert!(actions
                .iter()
                .any(|a| Some(&a.id) == item.action_id.as_ref()));
        }
        assert_eq!(
            resolve_activity_url("open/12345").as_deref(),
            Some("https://www.strava.com/activities/12345")
        );
        assert_eq!(resolve_activity_url("open/not-a-number"), None);
        assert_eq!(
            resolve_activity_url("open-training").as_deref(),
            Some(STRAVA_TRAINING_URL)
        );
    }

    #[test]
    fn unauthorized_card_exposes_connect_action() {
        let card = build_unauthorized_card("u1".into());
        assert!(card.empty_state.is_some());
        assert_eq!(card.card_action_ids, Some(vec!["connect".into()]));
        assert_eq!(card.actions.unwrap()[0].id, "connect");
    }
}
