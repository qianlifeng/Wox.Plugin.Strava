export default {
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/authorize") {
      const clientId = STRAVA_CLIENT_ID;
      const state = url.searchParams.get("state");
      const scope =
        url.searchParams.get("scope") || "activity:read_all,activity:write";
      if (!clientId || !state) {
        return new Response("Missing client_id or state", { status: 400 });
      }

      const redirectUri = `${url.origin}/callback`;
      const authorizeUrl = new URL("https://www.strava.com/oauth/authorize");
      authorizeUrl.searchParams.set("client_id", clientId);
      authorizeUrl.searchParams.set("response_type", "code");
      authorizeUrl.searchParams.set("redirect_uri", redirectUri);
      authorizeUrl.searchParams.set("scope", scope);
      authorizeUrl.searchParams.set("state", state);
      authorizeUrl.searchParams.set("approval_prompt", "auto");
      return Response.redirect(authorizeUrl.toString(), 302);
    }

    if (url.pathname === "/callback") {
      const code = url.searchParams.get("code");
      const state = url.searchParams.get("state");
      const error = url.searchParams.get("error");
      if (!state) {
        return new Response("Missing state", { status: 400 });
      }

      let deeplinkBase = "wox://plugin/c6f8712d-18a5-46f2-92e1-603964f4dd00";
      try {
        const payload = JSON.parse(base64UrlDecode(state));
        deeplinkBase = payload.deeplink || "";
      } catch {
        return new Response("Invalid state", { status: 400 });
      }

      if (!deeplinkBase) {
        return new Response("Missing deeplink in state", { status: 400 });
      }

      const deepUrl = new URL(deeplinkBase);
      deepUrl.searchParams.set("state", state);
      if (!error && code) {
        try {
          const tokenPayload = await exchangeToken(code);
          deepUrl.searchParams.set(
            "access_token",
            tokenPayload.access_token || ""
          );
          deepUrl.searchParams.set(
            "refresh_token",
            tokenPayload.refresh_token || ""
          );
          deepUrl.searchParams.set(
            "expires_at",
            String(tokenPayload.expires_at || "")
          );
          deepUrl.searchParams.set(
            "expires_in",
            String(tokenPayload.expires_in || "")
          );
          deepUrl.searchParams.set("token_type", tokenPayload.token_type || "");
        } catch {
          deepUrl.searchParams.set("error", "token_exchange_failed");
        }
      }
      if (error) {
        deepUrl.searchParams.set("error", error);
      } else if (!code) {
        deepUrl.searchParams.set("error", "missing_code");
      }

      const html = buildStatusPage({
        ok: !error && !!code,
        message: error
          ? "Authorization failed"
          : "Successfully connected to Strava",
        detail: error || "You can return to Wox to use the Strava plugin.",
        deeplink: deepUrl.toString(),
      });

      return new Response(html, {
        status: 200,
        headers: {
          "Content-Type": "text/html; charset=utf-8",
          "Cache-Control": "no-store",
        },
      });
    }

    if (url.pathname === "/refresh") {
      if (request.method !== "POST") {
        return new Response("Method not allowed", { status: 405 });
      }
      const body = await request.text();
      const params = new URLSearchParams(body);
      const refreshToken = params.get("refresh_token");
      if (!refreshToken) {
        return new Response("Missing refresh_token", { status: 400 });
      }
      try {
        const payload = await refreshAccessToken(refreshToken);
        return Response.json(payload);
      } catch {
        return new Response("Refresh failed", { status: 500 });
      }
    }

    return new Response("Not found", { status: 404 });
  },
};

function base64UrlDecode(input) {
  let base = input.replace(/-/g, "+").replace(/_/g, "/");
  while (base.length % 4 !== 0) {
    base += "=";
  }
  const binary = atob(base);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return new TextDecoder().decode(bytes);
}

async function exchangeToken(code) {
  const payload = new URLSearchParams({
    client_id: STRAVA_CLIENT_ID,
    client_secret: STRAVA_CLIENT_SECRET,
    code,
    grant_type: "authorization_code",
  });
  const response = await fetch("https://www.strava.com/oauth/token", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: payload.toString(),
  });
  if (!response.ok) {
    throw new Error("Token exchange failed");
  }
  return await response.json();
}

async function refreshAccessToken(refreshToken) {
  const payload = new URLSearchParams({
    client_id: STRAVA_CLIENT_ID,
    client_secret: STRAVA_CLIENT_SECRET,
    refresh_token: refreshToken,
    grant_type: "refresh_token",
  });
  const response = await fetch("https://www.strava.com/oauth/token", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: payload.toString(),
  });
  if (!response.ok) {
    throw new Error("Refresh failed");
  }
  return await response.json();
}

function buildStatusPage({ ok, message, detail, deeplink }) {
  const buttonText = ok ? "Open Wox" : "Back to Wox";
  return `<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width,initial-scale=1" />
    <title>Strava Authorization</title>
    <style>
      :root { color-scheme: dark; }
      body {
        margin: 0;
        font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
        background: radial-gradient(circle at top, #2b2b2f 0%, #0f1012 60%);
        color: #f5f5f5;
        min-height: 100vh;
        display: grid;
        place-items: center;
      }
      .card {
        text-align: center;
        padding: 64px 40px;
        max-width: 520px;
      }
      h1 {
        font-size: 40px;
        margin: 0 0 16px;
      }
      p {
        color: #c8c8c8;
        line-height: 1.6;
        margin: 0 0 32px;
      }
      .btn {
        display: inline-block;
        padding: 12px 24px;
        border-radius: 10px;
        background: ${ok ? "#ff7a1a" : "#666"};
        color: #0f0f0f;
        text-decoration: none;
        font-weight: 600;
      }
      .hint { margin-top: 16px; font-size: 12px; color: #8d8d8d; }
    </style>
  </head>
  <body>
    <div class="card">
      <h1>${message}</h1>
      <p>${detail}</p>
      <a class="btn" href="${deeplink}">${buttonText}</a>
      <div class="hint">If the button doesn't work, open Wox manually.</div>
    </div>
    <script>
      setTimeout(() => {
        window.location.href = ${JSON.stringify(deeplink)};
      }, 600);
    </script>
  </body>
</html>`;
}

const STRAVA_CLIENT_ID = "";
const STRAVA_CLIENT_SECRET = "";
