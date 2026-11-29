import assert from "node:assert/strict";
import test from "node:test";

import worker, {
  aggregateReleases,
  anonymousVisitorId,
  hasAdminSession,
  isInstallerAsset,
  isPortableAsset,
  safePath,
  sessionCookie,
} from "./worker.mjs";

test("aggregateReleases counts executable downloads without checksum assets", () => {
  const result = aggregateReleases([
    {
      tag_name: "v0.43.2",
      name: "Ceiling 0.43.2",
      published_at: "2026-07-13T00:00:00Z",
      assets: [
        { name: "Ceiling-0.43.2-Setup.exe", download_count: 14 },
        { name: "Ceiling-0.43.2-portable.exe", download_count: 6 },
        { name: "Ceiling-0.43.2-Setup.exe.sha256", download_count: 80 },
      ],
    },
  ]);

  assert.equal(result.total, 20);
  assert.equal(result.installer, 14);
  assert.equal(result.portable, 6);
  assert.equal(result.latest, 20);
  assert.equal(result.releases[0].assets.length, 2);
});

test("safePath accepts local paths and rejects untrusted values", () => {
  assert.equal(safePath("/download?from=hero"), "/download?from=hero");
  assert.equal(safePath("https://example.com"), "/");
  assert.equal(safePath(null), "/");
});

test("visitor identifiers are pseudonymous and rotate every 30 days", async () => {
  const request = new Request("https://ceiling.win", {
    headers: { "CF-Connecting-IP": "192.0.2.10", "User-Agent": "Ceiling test" },
  });
  const first = await anonymousVisitorId(request, "test-salt", 0);
  const samePeriod = await anonymousVisitorId(request, "test-salt", 29 * 24 * 60 * 60 * 1000);
  const nextPeriod = await anonymousVisitorId(request, "test-salt", 30 * 24 * 60 * 60 * 1000);

  assert.equal(first, samePeriod);
  assert.notEqual(first, nextPeriod);
});

test("admin session signatures enforce their server-side expiry", async () => {
  const issuedAt = 1_000_000;
  const setCookie = await sessionCookie("test-admin-token", issuedAt);
  const cookie = setCookie.split(";")[0];
  const request = new Request("https://ceiling.win/admin", { headers: { Cookie: cookie } });
  const expiresAt = Number(cookie.split("=")[1].split(".")[0]);

  assert.equal(await hasAdminSession(request, { ADMIN_TOKEN: "test-admin-token" }, expiresAt - 1), true);
  assert.equal(await hasAdminSession(request, { ADMIN_TOKEN: "test-admin-token" }, expiresAt), false);
  assert.equal(await hasAdminSession(request, { ADMIN_TOKEN: "different-token" }, expiresAt - 1), false);
});

test("admin routes fail closed and accept a valid token", async () => {
  const env = {
    ADMIN_TOKEN: "test-admin-token",
    ASSETS: {
      fetch: async () => new Response("admin dashboard", { headers: { "Content-Type": "text/html" } }),
    },
  };
  const ctx = { waitUntil() {} };
  const login = await worker.fetch(new Request("https://ceiling.win/admin"), env, ctx);
  assert.equal(login.status, 401);
  assert.match(await login.text(), /Ceiling analytics/);

  const wrong = await worker.fetch(new Request("https://ceiling.win/admin/session", {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: "https://ceiling.win" },
    body: JSON.stringify({ token: "wrong" }),
  }), env, ctx);
  assert.equal(wrong.status, 401);

  const session = await worker.fetch(new Request("https://ceiling.win/admin/session", {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: "https://ceiling.win" },
    body: JSON.stringify({ token: "test-admin-token" }),
  }), env, ctx);
  assert.equal(session.status, 200);
  const setCookie = session.headers.get("Set-Cookie");
  assert.match(setCookie, /HttpOnly/);
  assert.match(setCookie, /Secure/);
  assert.match(setCookie, /SameSite=Strict/);
  const cookie = setCookie.split(";")[0];

  const dashboard = await worker.fetch(new Request("https://ceiling.win/admin", {
    headers: { Cookie: cookie },
  }), env, ctx);
  assert.equal(dashboard.status, 200);
  assert.equal(dashboard.headers.get("Cache-Control"), "private, no-store");
  assert.equal(await dashboard.text(), "admin dashboard");
});

test("admin routes reject cross-origin login and direct private assets", async () => {
  const env = { ADMIN_TOKEN: "test-admin-token" };
  const crossOrigin = await worker.fetch(new Request("https://ceiling.win/admin/session", {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: "https://example.com" },
    body: JSON.stringify({ token: "test-admin-token" }),
  }), env, { waitUntil() {} });
  assert.equal(crossOrigin.status, 401);

  const privateAsset = await worker.fetch(
    new Request("https://ceiling.win/_private/admin-dashboard.txt"),
    env,
    { waitUntil() {} },
  );
  assert.equal(privateAsset.status, 404);
});

test("star count endpoint returns a number and degrades to null on failure", async () => {
  const store = new Map();
  const originalCaches = globalThis.caches;
  const originalFetch = globalThis.fetch;
  globalThis.caches = {
    default: {
      match: async (request) => store.get(request.url),
      put: async (request, response) => { store.set(request.url, response); },
    },
  };
  const ctx = { waitUntil(promise) { return promise; } };

  try {
    globalThis.fetch = async () => new Response(JSON.stringify({ stargazers_count: 42 }), { status: 200 });
    const ok = await worker.fetch(new Request("https://ceiling.win/api/stars"), {}, ctx);
    assert.equal(ok.status, 200);
    assert.deepEqual(await ok.json(), { stars: 42 });

    store.clear();
    globalThis.fetch = async () => { throw new Error("network down"); };
    const degraded = await worker.fetch(new Request("https://ceiling.win/api/stars"), {}, ctx);
    assert.deepEqual(await degraded.json(), { stars: null });
    assert.equal(degraded.headers.get("Cache-Control"), "no-store");

    const rejected = await worker.fetch(new Request("https://ceiling.win/api/stars", { method: "POST" }), {}, ctx);
    assert.equal(rejected.status, 405);
  } finally {
    globalThis.fetch = originalFetch;
    globalThis.caches = originalCaches;
  }
});

test("event capture is a no-op when analytics is not configured", async () => {
  const response = await worker.fetch(new Request("https://ceiling.win/api/events", {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: "https://ceiling.win" },
    body: JSON.stringify({ event: "$pageview", pathname: "/" }),
  }), {}, { waitUntil() {} });
  assert.equal(response.status, 204);
});

test("public assets include baseline security headers", async () => {
  const env = {
    ASSETS: { fetch: async () => new Response("page", { headers: { "Content-Type": "text/html" } }) },
  };
  const response = await worker.fetch(new Request("https://ceiling.win/"), env, { waitUntil() {} });

  assert.equal(response.status, 200);
  assert.equal(response.headers.get("Referrer-Policy"), "strict-origin-when-cross-origin");
  assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
  assert.match(response.headers.get("Permissions-Policy"), /camera=\(\)/);
});

test("www requests redirect to the canonical host", async () => {
  const response = await worker.fetch(
    new Request("https://www.ceiling.win/privacy/?from=test"),
    {},
    { waitUntil() {} },
  );

  assert.equal(response.status, 301);
  assert.equal(response.headers.get("Location"), "https://ceiling.win/privacy/?from=test");
});

test("the Store bundle is not the installer", () => {
  assert.equal(isInstallerAsset("Ceiling-1.5.53-Setup.exe"), true);
  assert.equal(isInstallerAsset("Ceiling-1.5.53-Store-Setup.exe"), false);
  assert.equal(isInstallerAsset("ceiling-1.5.53-store-setup.EXE"), false);
  assert.equal(isInstallerAsset("Ceiling-1.5.53-Setup.exe.sha256"), false);
  assert.equal(isInstallerAsset("Ceiling-1.5.53-portable.exe"), false);
  assert.equal(isPortableAsset("Ceiling-1.5.53-portable.exe"), true);
  assert.equal(isPortableAsset("Ceiling-1.5.53-Setup.exe"), false);
});

test("aggregateReleases does not count the Store bundle as an installer download", () => {
  const result = aggregateReleases([
    {
      tag_name: "v1.5.53",
      assets: [
        { name: "Ceiling-1.5.53-Store-Setup.exe", download_count: 100 },
        { name: "Ceiling-1.5.53-Setup.exe", download_count: 14 },
        { name: "Ceiling-1.5.53-portable.exe", download_count: 6 },
      ],
    },
  ]);

  assert.equal(result.installer, 14);
  assert.equal(result.portable, 6);
});

// Runs the worker against a fake GitHub "latest release" with these assets.
async function withLatestRelease(release, run) {
  const store = new Map();
  const originalCaches = globalThis.caches;
  const originalFetch = globalThis.fetch;
  globalThis.caches = {
    default: {
      match: async (request) => store.get(request.url)?.clone(),
      put: async (request, response) => { store.set(request.url, response); },
    },
  };
  globalThis.fetch = async () =>
    release === null
      ? new Response("rate limited", { status: 403 })
      : new Response(JSON.stringify(release), { status: 200 });
  try {
    await run({ waitUntil(promise) { return promise; } });
  } finally {
    globalThis.fetch = originalFetch;
    globalThis.caches = originalCaches;
  }
}

function asset(name) {
  return { name, browser_download_url: `https://github.com/btsouth/ceiling/releases/download/v1.5.53/${name}` };
}

test("/download serves the installer whatever order the assets are listed in", async () => {
  const installer = asset("Ceiling-1.5.53-Setup.exe");
  const storeBundle = asset("Ceiling-1.5.53-Store-Setup.exe");
  const portable = asset("Ceiling-1.5.53-portable.exe");

  for (const assets of [
    [installer, storeBundle, portable],
    [storeBundle, installer, portable],
    [portable, storeBundle, installer],
  ]) {
    await withLatestRelease({ assets }, async (ctx) => {
      const response = await worker.fetch(new Request("https://ceiling.win/download"), {}, ctx);
      assert.equal(response.status, 302);
      assert.equal(response.headers.get("Location"), installer.browser_download_url);

      const trailingSlash = await worker.fetch(new Request("https://ceiling.win/download/"), {}, ctx);
      assert.equal(trailingSlash.headers.get("Location"), installer.browser_download_url);

      const portableResponse = await worker.fetch(
        new Request("https://ceiling.win/download/portable"),
        {},
        ctx,
      );
      assert.equal(portableResponse.status, 302);
      assert.equal(portableResponse.headers.get("Location"), portable.browser_download_url);
    });
  }
});

test("/download falls back to the releases page when there is no installer", async () => {
  const releasesPage = "https://github.com/btsouth/ceiling/releases/latest";

  // Only the Store bundle is attached: it must not stand in for the installer.
  await withLatestRelease({ assets: [asset("Ceiling-1.5.53-Store-Setup.exe")] }, async (ctx) => {
    const response = await worker.fetch(new Request("https://ceiling.win/download"), {}, ctx);
    assert.equal(response.status, 302);
    assert.equal(response.headers.get("Location"), releasesPage);
  });

  await withLatestRelease(null, async (ctx) => {
    const response = await worker.fetch(new Request("https://ceiling.win/download"), {}, ctx);
    assert.equal(response.status, 302);
    assert.equal(response.headers.get("Location"), releasesPage);
  });
});

// Posts to /api/events with analytics configured and reports what was forwarded.
async function postEvent(body, headers = {}) {
  const forwarded = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    forwarded.push({ url: String(url), body: JSON.parse(init.body) });
    return new Response(null, { status: 200 });
  };
  const pending = [];
  try {
    const response = await worker.fetch(
      new Request("https://ceiling.win/api/events", {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: "https://ceiling.win", ...headers },
        body,
      }),
      { POSTHOG_PUBLIC_KEY: "phc_test", ANALYTICS_SALT: "test-salt" },
      { waitUntil(promise) { pending.push(promise); } },
    );
    await Promise.all(pending);
    return { response, forwarded };
  } finally {
    globalThis.fetch = originalFetch;
  }
}

test("an oversized body without Content-Length is cut off while it is read", async () => {
  // 256 KiB in 1 KiB chunks. Reading stops a few chunks past the 4 KiB limit
  // instead of buffering the whole body first.
  let pulled = 0;
  let cancelled = false;
  const body = new ReadableStream({
    pull(controller) {
      if (pulled === 256) {
        controller.close();
        return;
      }
      pulled += 1;
      controller.enqueue(new TextEncoder().encode("x".repeat(1024)));
    },
    cancel() {
      cancelled = true;
    },
  });
  const forwarded = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async (url) => {
    forwarded.push(String(url));
    return new Response(null, { status: 200 });
  };
  try {
    const request = new Request("https://ceiling.win/api/events", {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: "https://ceiling.win" },
      body,
      duplex: "half",
    });
    assert.equal(request.headers.get("Content-Length"), null);
    const response = await worker.fetch(
      request,
      { POSTHOG_PUBLIC_KEY: "phc_test", ANALYTICS_SALT: "test-salt" },
      { waitUntil() {} },
    );
    assert.equal(response.status, 204);
    assert.equal(forwarded.length, 0);
    assert.equal(cancelled, true, "the reader is cancelled once over the limit");
    assert.ok(pulled < 16, `read ${pulled} KiB of an oversized body`);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("a body of exactly the size limit is read, and a POST with no body is ignored", async () => {
  const base = JSON.stringify({ event: "$pageview", pathname: "/", padding: "" });
  const atLimit = JSON.stringify({
    event: "$pageview",
    pathname: "/",
    padding: "x".repeat(4096 - base.length),
  });
  assert.equal(new TextEncoder().encode(atLimit).byteLength, 4096);
  const accepted = await postEvent(atLimit);
  assert.equal(accepted.forwarded.length, 1);

  const empty = await postEvent(undefined);
  assert.equal(empty.response.status, 204);
  assert.equal(empty.forwarded.length, 0);
});

test("a valid event is forwarded once analytics is configured", async () => {
  const { response, forwarded } = await postEvent(
    JSON.stringify({ event: "download_clicked", pathname: "/", asset: "installer", release: "v1.5.53" }),
  );

  assert.equal(response.status, 204);
  assert.equal(forwarded.length, 1);
  assert.match(forwarded[0].url, /\/i\/v0\/e\/$/);
  assert.equal(forwarded[0].body.event, "download_clicked");
  assert.equal(forwarded[0].body.api_key, "phc_test");
  assert.equal(forwarded[0].body.properties.asset, "installer");
  assert.equal(forwarded[0].body.properties.$pathname, "/");
});

test("event bodies that are not JSON objects are ignored without an error", async () => {
  for (const body of ["null", "[]", "\"$pageview\"", "42", "true", "{ not json", ""]) {
    const { response, forwarded } = await postEvent(body);
    assert.equal(response.status, 204, `status for body ${body}`);
    assert.equal(forwarded.length, 0, `nothing forwarded for body ${body}`);
  }
});

test("events are ignored without this site's Origin, for unknown names and when oversized", async () => {
  const pageview = JSON.stringify({ event: "$pageview", pathname: "/" });

  const noOrigin = await postEvent(pageview, { Origin: "" });
  assert.equal(noOrigin.response.status, 204);
  assert.equal(noOrigin.forwarded.length, 0);

  const otherOrigin = await postEvent(pageview, { Origin: "https://example.com" });
  assert.equal(otherOrigin.forwarded.length, 0);

  const unknownEvent = await postEvent(JSON.stringify({ event: "made_up", pathname: "/" }));
  assert.equal(unknownEvent.forwarded.length, 0);

  const oversized = await postEvent(
    JSON.stringify({ event: "$pageview", pathname: "/", padding: "x".repeat(5000) }),
  );
  assert.equal(oversized.response.status, 204);
  assert.equal(oversized.forwarded.length, 0);

  const accepted = await postEvent(pageview);
  assert.equal(accepted.forwarded.length, 1);
});

test("admin login rejects a body that is not a JSON object", async () => {
  const env = { ADMIN_TOKEN: "test-admin-token" };
  for (const body of ["null", "[]", "\"test-admin-token\""]) {
    const response = await worker.fetch(new Request("https://ceiling.win/admin/session", {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: "https://ceiling.win" },
      body,
    }), env, { waitUntil() {} });
    assert.equal(response.status, 401, `status for body ${body}`);
  }
});
