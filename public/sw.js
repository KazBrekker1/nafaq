// Nafaq PWA Service Worker — offline shell caching with network-first navigation.
const CACHE_NAME = "nafaq-pwa-v1";

self.addEventListener("install", (event) => {
  self.skipWaiting();
  event.waitUntil(
    caches.open(CACHE_NAME).then((cache) =>
      cache.addAll(["./", "./manifest.webmanifest", "./favicon.svg", "./icon-192.png"]).catch(() => {
        // Ignore individual precache failures (e.g. during dev)
      }),
    ),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys.filter((key) => key !== CACHE_NAME).map((key) => caches.delete(key)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (event) => {
  const { request } = event;
  if (request.method !== "GET") return;

  const url = new URL(request.url);
  // Only cache same-origin HTTP(S) requests; never intercept relay or external calls.
  if (url.origin !== self.location.origin) return;

  // Navigation requests: network-first with cached SPA fallback for offline launch.
  if (request.mode === "navigate") {
    event.respondWith(
      fetch(request)
        .then((response) => {
          if (response.ok) {
            const copy = response.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put("./", copy));
            return response;
          }
          if (response.status === 404) {
            return caches.match("./").then((cached) => cached || response);
          }
          return response;
        })
        .catch(() => caches.match("./").then((cached) => cached || caches.match(request))),
    );
    return;
  }

  // Immutable hashed assets, Wasm binaries, and icons: stale-while-revalidate.
  event.respondWith(
    caches.match(request).then((cached) => {
      const networkFetch = fetch(request)
        .then((response) => {
          if (response.ok) {
            const copy = response.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put(request, copy));
          }
          return response;
        })
        .catch(() => cached);
      return cached || networkFetch;
    }),
  );
});
