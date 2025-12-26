from __future__ import annotations

import asyncio
import base64
import json
import time
import urllib.error
import urllib.parse
import urllib.request
import webbrowser
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Any, Dict, List, Optional
from uuid import uuid4

from wox_plugin import (
    ActionContext,
    ChangeQueryParam,
    Context,
    LogLevel,
    Plugin,
    PluginInitParams,
    PublicAPI,
    Query,
    QueryType,
    Result,
    ResultAction,
    ResultTail,
    ResultTailType,
    WoxImage,
    WoxImageType,
)

STRAVA_API_BASE = "https://www.strava.com/api/v3"
STRAVA_WORKER_URL = "https://strava.qlf.workers.dev"
STRAVA_WOX_DEEPLINK_BASE = "wox://plugin/c6f8712d-18a5-46f2-92e1-603964f4dd00"
STRAVA_MAPBOX_STYLE = "outdoors-v12"
STRAVA_MAPBOX_WIDTH = 860
STRAVA_MAPBOX_HEIGHT = 360
STRAVA_MAPBOX_PADDING = "40,40,80"
TOKEN_REFRESH_INTERVAL = 55 * 60
ACTIVITY_REFRESH_INTERVAL = 5 * 60
ACTIVITY_CACHE_TTL = 120
PLUGIN_ICON = WoxImage(image_type=WoxImageType.RELATIVE, image_data="image/app.png")
OPEN_IN_BROWSER_ICON = WoxImage(image_type=WoxImageType.EMOJI, image_data="🌐")


@dataclass
class StravaSettings:
    refresh_token: str
    access_token: str
    access_token_expires_at: int
    max_results: int
    distance_unit: str


class StravaPlugin(Plugin):
    api: PublicAPI

    async def init(self, ctx: Context, init_params: PluginInitParams) -> None:
        self.api = init_params.api
        self._activity_cache: List[Dict[str, Any]] = []
        self._activity_cache_ts = 0.0
        self._activity_lock = asyncio.Lock()
        self._bg_task = asyncio.create_task(self._background_refresh())
        await self.api.on_deep_link(ctx, self.handle_deep_link)
        await self.api.on_unload(ctx, self._shutdown)

    async def query(self, ctx: Context, query: Query) -> List[Result]:
        search_term = (query.search or "").strip().lower()
        if query.command == "login":
            return [self._connect_result("i18n:connect_subtitle_login")]
        if query.command == "logout":
            return [self._logout_result()]

        settings = await self._load_settings(ctx)
        if not self._has_required_settings(settings):
            return [self._connect_result("i18n:connect_subtitle_missing_worker")]

        if not settings.refresh_token:
            return [self._unauthorized_result()]

        try:
            activities = await self._get_activities_cached(ctx, settings)
        except Exception as exc:
            await self.api.log(ctx, LogLevel.ERROR, f"Failed to load Strava activities: {exc}")
            return [
                Result(
                    title="i18n:load_failed_title",
                    sub_title="i18n:load_failed_subtitle",
                    icon=PLUGIN_ICON,
                    actions=[self._connect_action()],
                )
            ]

        filtered = self._filter_activities(activities, search_term)
        if not filtered:
            return [
                Result(
                    title="i18n:no_activities_title",
                    sub_title="i18n:no_activities_subtitle",
                    icon=PLUGIN_ICON,
                    actions=[self._connect_action()],
                )
            ]

        return [self._activity_result(ctx, activity, settings.distance_unit) for activity in filtered]

    async def handle_deep_link(self, ctx: Context, params: Dict[str, str]) -> None:
        await self.api.log(ctx, LogLevel.INFO, f"Handling deep link with params: {params}")

        error = params.get("error")
        if error:
            await self.api.notify(ctx, "i18n:notify_auth_failed")
            await self.api.log(ctx, LogLevel.ERROR, f"Strava authorization failed: {error}")
            return

        state = params.get("state", "")
        if not state:
            await self.api.notify(ctx, "i18n:notify_missing_state")
            return

        saved_state = await self._get_setting(ctx, "oauth_state")
        if not saved_state or saved_state != state:
            await self.api.notify(ctx, "i18n:notify_state_mismatch")
            return

        token_payload = self._extract_token_payload(params)
        if not token_payload:
            await self.api.notify(ctx, "i18n:notify_missing_token")
            return

        await self._persist_token_payload(ctx, token_payload)
        await self.api.save_setting(ctx, "oauth_state", "", False)
        await self.api.notify(ctx, "i18n:notify_auth_success")
        await self.api.change_query(ctx, ChangeQueryParam(query_type=QueryType.INPUT, query_text="strava "))

    async def open_activity(self, ctx: Context, action_context: ActionContext) -> None:
        await self.api.log(
            ctx,
            LogLevel.INFO,
            f"open_activity: result_id={action_context.result_id} action_id={action_context.result_action_id} context_data={action_context.context_data}",
        )
        url = action_context.context_data.get("url")
        if not url:
            await self.api.notify(ctx, "i18n:notify_no_url")
            return
        await asyncio.to_thread(webbrowser.open, url)

    async def connect_strava(self, ctx: Context, action_context: ActionContext) -> None:
        ctx = Context.new()
        worker_base = STRAVA_WORKER_URL.rstrip("/")
        if not worker_base:
            await self.api.notify(ctx, "i18n:notify_missing_worker")
            return

        deeplink_base = STRAVA_WOX_DEEPLINK_BASE
        state_payload = self._build_state_payload(deeplink_base)
        await self.api.save_setting(ctx, "oauth_state", state_payload, False)

        authorize_url = self._build_worker_authorize_url(
            worker_base=worker_base,
            state=state_payload,
        )

        await asyncio.to_thread(webbrowser.open, authorize_url)
        await self.api.notify(ctx, "i18n:notify_browser_opened")

    async def logout_strava(self, ctx: Context, action_context: ActionContext) -> None:
        await self.api.save_setting(ctx, "access_token", "", False)
        await self.api.save_setting(ctx, "refresh_token", "", False)
        await self.api.save_setting(ctx, "access_token_expires_at", "0", False)
        await self.api.save_setting(ctx, "oauth_state", "", False)
        self._activity_cache = []
        self._activity_cache_ts = 0.0
        await self.api.notify(ctx, "i18n:notify_tokens_cleared")

    def _connect_result(self, message: str) -> Result:
        return Result(
            title="i18n:connect_title",
            sub_title=message,
            icon=PLUGIN_ICON,
            actions=[self._connect_action()],
        )

    def _logout_result(self) -> Result:
        return Result(
            title="i18n:logout_title",
            sub_title="i18n:logout_subtitle",
            icon=PLUGIN_ICON,
            actions=[self._logout_action()],
        )

    def _unauthorized_result(self) -> Result:
        return Result(
            title="i18n:unauthorized_title",
            sub_title="i18n:unauthorized_subtitle",
            icon=PLUGIN_ICON,
        )

    def _connect_action(self) -> ResultAction:
        return ResultAction(
            name="i18n:action_connect",
            action=self.connect_strava,
            prevent_hide_after_action=True,
        )

    def _logout_action(self) -> ResultAction:
        return ResultAction(
            name="i18n:action_logout",
            action=self.logout_strava,
            prevent_hide_after_action=True,
        )

    async def _load_settings(self, ctx: Context) -> StravaSettings:
        refresh_token = await self._get_setting(ctx, "refresh_token")
        access_token = await self._get_setting(ctx, "access_token")
        access_token_expires_at = int(await self._get_setting(ctx, "access_token_expires_at") or 0)
        max_results_raw = await self._get_setting(ctx, "max_results")
        distance_unit = (await self._get_setting(ctx, "distance_unit") or "km").lower()

        try:
            max_results = int(max_results_raw or 30)
        except ValueError:
            max_results = 30
        if max_results <= 0:
            max_results = 30

        if distance_unit not in {"km", "mi"}:
            distance_unit = "km"

        return StravaSettings(
            refresh_token=refresh_token,
            access_token=access_token,
            access_token_expires_at=access_token_expires_at,
            max_results=max_results,
            distance_unit=distance_unit,
        )

    def _has_required_settings(self, settings: StravaSettings) -> bool:
        return bool(STRAVA_WORKER_URL)

    async def _ensure_access_token(self, ctx: Context, settings: StravaSettings) -> str:
        if not settings.refresh_token:
            raise RuntimeError("No refresh token. Connect to Strava first.")
        now = int(time.time())
        if settings.access_token and settings.access_token_expires_at > now + 60:
            return settings.access_token

        token_payload = await self._refresh_access_token()
        await self._persist_token_payload(ctx, token_payload)
        access_token = token_payload.get("access_token", "")
        if not access_token:
            raise RuntimeError("Strava OAuth response missing access_token")
        return access_token

    async def _get_activities(self, access_token: str, max_results: int) -> List[Dict[str, Any]]:
        per_page = min(max_results, 200)
        activities: List[Dict[str, Any]] = []
        page = 1

        while len(activities) < max_results:
            params = {"per_page": str(per_page), "page": str(page)}
            url = f"{STRAVA_API_BASE}/athlete/activities?{urllib.parse.urlencode(params)}"
            data = await self._get_json(url, headers={"Authorization": f"Bearer {access_token}"})
            if not isinstance(data, list):
                raise RuntimeError("Unexpected response from Strava activities endpoint.")
            if not data:
                break
            activities.extend(data)
            if len(data) < per_page:
                break
            page += 1

        return activities[:max_results]

    def _filter_activities(self, activities: List[Dict[str, Any]], search_term: str) -> List[Dict[str, Any]]:
        if not search_term:
            return activities
        filtered = []
        for activity in activities:
            name = str(activity.get("name", "")).lower()
            sport_type = str(activity.get("sport_type", "")).lower()
            if search_term in name or search_term in sport_type:
                filtered.append(activity)
        return filtered

    def _activity_result(self, ctx: Context, activity: Dict[str, Any], distance_unit: str) -> Result:
        activity_id = activity.get("id")
        if activity_id is None:
            try:
                asyncio.get_running_loop()
                asyncio.create_task(
                    self.api.log(
                        ctx,
                        LogLevel.WARNING,
                        f"Activity missing id. Payload={json.dumps(activity, ensure_ascii=True)}",
                    )
                )
            except RuntimeError:
                pass
        name = activity.get("name", "Untitled Activity")
        sport_type = activity.get("sport_type", activity.get("type", "Workout"))
        date_text = self._format_date(activity.get("start_date_local"))
        distance_text = self._format_distance(activity.get("distance", 0.0), distance_unit)
        duration_text = self._format_duration(activity.get("elapsed_time", 0))
        url = f"https://www.strava.com/activities/{activity_id}"

        subtitle_parts = [sport_type, date_text]
        tails = []
        if distance_text:
            tails.append(ResultTail(type=ResultTailType.TEXT, text=distance_text))
        if duration_text:
            tails.append(ResultTail(type=ResultTailType.TEXT, text=duration_text))

        return Result(
            title=name,
            sub_title=" · ".join(part for part in subtitle_parts if part),
            icon=PLUGIN_ICON,
            tails=tails,
            actions=[
                ResultAction(
                    name="i18n:action_open_browser",
                    icon=OPEN_IN_BROWSER_ICON,
                    action=self.open_activity,
                    is_default=True,
                    context_data={"url": url},
                )
            ],
        )

    def _build_worker_authorize_url(self, worker_base: str, state: str) -> str:
        params = {
            "state": state,
            "scope": "activity:read_all,activity:write",
        }
        return f"{worker_base}/authorize?{urllib.parse.urlencode(params)}"

    async def _refresh_access_token(self) -> Dict[str, Any]:
        worker_base = STRAVA_WORKER_URL.rstrip("/")
        if not worker_base:
            raise RuntimeError("Missing STRAVA_WORKER_URL.")
        url = f"{worker_base}/refresh"
        refresh_token = await self._get_setting(Context.new(), "refresh_token")
        if not refresh_token:
            raise RuntimeError("Missing refresh token.")
        return await self._post_form(url, {"refresh_token": refresh_token})

    async def _persist_token_payload(self, ctx: Context, token_payload: Dict[str, Any]) -> None:
        access_token = token_payload.get("access_token", "")
        refresh_token = token_payload.get("refresh_token", "")
        expires_at = int(token_payload.get("expires_at", 0))

        if access_token:
            await self.api.save_setting(Context.new(), "access_token", access_token, False)
        if refresh_token:
            await self.api.save_setting(Context.new(), "refresh_token", refresh_token, False)
        if expires_at:
            await self.api.save_setting(Context.new(), "access_token_expires_at", str(expires_at), False)

    async def _get_setting(self, ctx: Context, key: str) -> str:
        try:
            return await self.api.get_setting(ctx, key)
        except Exception:
            return ""

    async def _get_json(self, url: str, headers: Optional[Dict[str, str]] = None) -> Any:
        def _do_request() -> Any:
            request = urllib.request.Request(url, headers=headers or {})
            try:
                with urllib.request.urlopen(request, timeout=20) as response:
                    body = response.read().decode("utf-8")
                    return json.loads(body)
            except urllib.error.HTTPError as exc:
                body = exc.read().decode("utf-8") if exc.fp else ""
                raise RuntimeError(body or f"HTTP error {exc.code}") from exc

        return await asyncio.to_thread(_do_request)

    async def _post_form(self, url: str, data: Dict[str, str]) -> Dict[str, Any]:
        def _do_request() -> Dict[str, Any]:
            encoded = urllib.parse.urlencode(data).encode("utf-8")
            request = urllib.request.Request(url, data=encoded, method="POST")
            try:
                with urllib.request.urlopen(request, timeout=20) as response:
                    body = response.read().decode("utf-8")
                    return json.loads(body)
            except urllib.error.HTTPError as exc:
                body = exc.read().decode("utf-8") if exc.fp else ""
                raise RuntimeError(body or f"HTTP error {exc.code}") from exc

        payload = await asyncio.to_thread(_do_request)
        if not isinstance(payload, dict):
            raise RuntimeError("Unexpected Strava OAuth response.")
        if "message" in payload and payload.get("errors"):
            raise RuntimeError(payload["message"])
        return payload

    def _extract_token_payload(self, params: Dict[str, str]) -> Dict[str, Any]:
        access_token = params.get("access_token", "")
        refresh_token = params.get("refresh_token", "")
        expires_at = params.get("expires_at", "")
        expires_in = params.get("expires_in", "")
        token_type = params.get("token_type", "")

        if not access_token or not refresh_token:
            return {}

        if not expires_at and expires_in:
            try:
                expires_at = str(int(time.time()) + int(expires_in))
            except ValueError:
                expires_at = ""

        payload: Dict[str, Any] = {
            "access_token": access_token,
            "refresh_token": refresh_token,
            "expires_at": expires_at,
        }
        if token_type:
            payload["token_type"] = token_type
        return payload

    async def _get_activities_cached(self, ctx: Context, settings: StravaSettings) -> List[Dict[str, Any]]:
        now = time.time()
        if self._activity_cache and now - self._activity_cache_ts < ACTIVITY_CACHE_TTL:
            return self._activity_cache

        async with self._activity_lock:
            now = time.time()
            if self._activity_cache and now - self._activity_cache_ts < ACTIVITY_CACHE_TTL:
                return self._activity_cache

            access_token = await self._ensure_access_token(ctx, settings)
            activities = await self._get_activities(access_token, settings.max_results)
            self._activity_cache = activities
            self._activity_cache_ts = time.time()
            return activities

    async def _background_refresh(self) -> None:
        last_token_refresh = 0.0
        last_activity_refresh = 0.0
        while True:
            ctx = Context.new()
            try:
                await self.api.log(ctx, LogLevel.DEBUG, "Background refresh tick")
                settings = await self._load_settings(ctx)
                now = time.time()
                if settings.refresh_token and now - last_token_refresh > TOKEN_REFRESH_INTERVAL:
                    try:
                        await self._ensure_access_token(ctx, settings)
                        last_token_refresh = now
                        await self.api.log(ctx, LogLevel.INFO, "Background token refresh succeeded")
                    except Exception as exc:
                        await self.api.log(ctx, LogLevel.ERROR, f"Background token refresh failed: {exc}")

                if settings.refresh_token and now - last_activity_refresh > ACTIVITY_REFRESH_INTERVAL:
                    try:
                        await self._get_activities_cached(ctx, settings)
                        last_activity_refresh = now
                        await self.api.log(ctx, LogLevel.INFO, "Background activity refresh succeeded")
                    except Exception as exc:
                        await self.api.log(ctx, LogLevel.ERROR, f"Background activity refresh failed: {exc}")
            except Exception as exc:
                await self.api.log(ctx, LogLevel.ERROR, f"Background refresh error: {exc}")
            await asyncio.sleep(15)

    async def _shutdown(self, ctx: Context) -> None:
        if getattr(self, "_bg_task", None):
            self._bg_task.cancel()

    def _format_distance(self, meters: float, unit: str) -> str:
        if not meters:
            return ""
        if unit == "mi":
            miles = meters / 1609.34
            return f"{miles:.2f} mi"
        km = meters / 1000
        return f"{km:.2f} km"

    def _format_duration(self, seconds: int) -> str:
        if not seconds:
            return ""
        hours, remainder = divmod(int(seconds), 3600)
        minutes, secs = divmod(remainder, 60)
        if hours:
            return f"{hours:d}:{minutes:02d}:{secs:02d}"
        return f"{minutes:d}:{secs:02d}"

    def _format_date(self, iso_text: Optional[str]) -> str:
        if not iso_text:
            return ""
        try:
            normalized = iso_text.replace("Z", "+00:00")
            dt = datetime.fromisoformat(normalized)
            if dt.tzinfo is None:
                dt = dt.replace(tzinfo=timezone.utc)
            return dt.astimezone().strftime("%Y-%m-%d")
        except ValueError:
            return iso_text

    def _build_mapbox_url(self, polyline: str) -> str:
        encoded = urllib.parse.quote(polyline)
        width = urllib.parse.quote(str(STRAVA_MAPBOX_WIDTH))
        height = urllib.parse.quote(str(STRAVA_MAPBOX_HEIGHT))
        padding = urllib.parse.quote(STRAVA_MAPBOX_PADDING)
        style = urllib.parse.quote(STRAVA_MAPBOX_STYLE)
        return (
            "https://extensions-api-proxy.raycast.com/mapbox/styles/v1/mapbox/"
            f"{style}/static/path-5+f44-0.5({encoded})/auto/"
            f"{width}x{height}?padding={padding}"
        )

    def _safe_load_json(self, value: str) -> Dict[str, Any]:
        if not value:
            return {}
        try:
            return json.loads(value)
        except json.JSONDecodeError:
            return {}

    def _build_state_payload(self, deeplink_base: str) -> str:
        payload = {"nonce": uuid4().hex, "deeplink": deeplink_base}
        raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        return base64.urlsafe_b64encode(raw).decode("utf-8").rstrip("=")


plugin = StravaPlugin()
