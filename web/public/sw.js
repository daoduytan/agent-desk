const RAW_CACHE_VERSION = "/*__VITE_CACHE_VERSION__*/";
const CACHE_VERSION = RAW_CACHE_VERSION.includes("__VITE_CACHE_VERSION__")
  ? "dev"
  : RAW_CACHE_VERSION;
const CACHE_NAME = `agent-desk-shell-${CACHE_VERSION}`;
const SHELL_ASSETS = [
  "/",
  "/manifest.json",
  "/favicon.svg",
  "/icon-192.png",
  "/icon-512.png",
  "/icon-maskable-512.png",
  "/apple-touch-icon.png",
];

function shouldBypass(urlStr) {
  try {
    const url = new URL(urlStr, self.location.origin);
    if (url.origin !== self.location.origin) return true;
    if (url.protocol === "ws:" || url.protocol === "wss:") return true;
    const p = url.pathname || "/";
    return (
      p === "/sw.js" ||
      p === "/api" ||
      p.startsWith("/api/") ||
      p === "/ws" ||
      p.startsWith("/ws/") ||
      p === "/hook" ||
      p.startsWith("/hook/")
    );
  } catch (_) {
    return true;
  }
}

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.addAll(SHELL_ASSETS).catch(() => {}))
      .then(() => self.skipWaiting())
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys.map((key) => {
            if (key !== CACHE_NAME) {
              return caches.delete(key);
            }
            return undefined;
          })
        )
      )
      .then(() => self.clients.claim())
  );
});

self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (!req || req.method !== "GET" || shouldBypass(req.url)) {
    return;
  }

  const isNav =
    req.mode === "navigate" ||
    (req.headers.get("accept") || "").includes("text/html");
  if (isNav) {
    event.respondWith(
      fetch(req)
        .then((res) => {
          if (res && res.ok && !res.redirected) {
            const clone = res.clone();
            caches.open(CACHE_NAME).then((c) => c.put("/", clone));
          }
          return res;
        })
        .catch(() =>
          caches
            .match("/")
            .then(
              (r) =>
                r ||
                new Response("Offline", {
                  status: 503,
                  headers: { "Content-Type": "text/plain" },
                })
            )
        )
    );
    return;
  }

  event.respondWith(
    caches.match(req).then((cached) => {
      const networkFetch = fetch(req)
        .then((res) => {
          if (res && res.status === 200 && res.type === "basic") {
            const clone = res.clone();
            caches.open(CACHE_NAME).then((c) => c.put(req, clone));
          }
          return res;
        })
        .catch(() => cached || new Response("", { status: 504 }));
      event.waitUntil(networkFetch);
      return cached || networkFetch;
    })
  );
});

self.addEventListener("push", (event) => {
  let payload = {
    title: "Agent Desk",
    body: "New update from your session.",
    tag: "agent-desk",
    url: "/#/",
  };
  if (event.data) {
    try {
      const parsed = event.data.json();
      payload = {
        title: parsed.title || payload.title,
        body: parsed.body || payload.body,
        tag: parsed.tag || payload.tag,
        url: parsed.url || payload.url,
      };
    } catch (_) {
      const txt = event.data.text();
      if (txt) payload.body = txt;
    }
  }

  event.waitUntil(
    self.registration.showNotification(payload.title, {
      body: payload.body,
      tag: payload.tag,
      renotify: true,
      icon: "/icon-192.png",
      badge: "/icon-192.png",
      vibrate: [150, 70, 150],
      data: { url: payload.url },
    })
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const targetUrl =
    (event.notification.data && event.notification.data.url) || "/#/";
  const fullUrl = new URL(targetUrl, self.location.origin).href;

  event.waitUntil(
    self.clients
      .matchAll({ type: "window", includeUncontrolled: true })
      .then((windowClients) => {
        for (const client of windowClients) {
          if (client.url.startsWith(self.location.origin) && "focus" in client) {
            client.postMessage({ type: "NAVIGATE_HASH", url: targetUrl });
            return client.focus();
          }
        }
        if (self.clients.openWindow) {
          return self.clients.openWindow(fullUrl);
        }
        return undefined;
      })
  );
});
