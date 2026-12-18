// Highlights the download that matches the visitor's OS. Everything works
// without it: the button falls back to the GitHub release page. No network
// requests, no storage.
(function () {
  "use strict";

  var ua = navigator.userAgent || "";
  var platform = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || "";

  function detect() {
    if (/android/i.test(ua)) return "android";
    // iPadOS reports itself as a Mac; touch points give it away.
    if (/iphone|ipad|ipod/i.test(ua) || (/mac/i.test(platform) && navigator.maxTouchPoints > 1)) return "ios";
    if (/mac/i.test(platform) || /Mac OS X/.test(ua)) return "macos";
    if (/win/i.test(platform) || /Windows/.test(ua)) return "windows";
    if (/CrOS/.test(ua)) return null;
    if (/linux|x11/i.test(platform) || /Linux|X11/.test(ua)) return "linux";
    return null;
  }

  var os = detect();
  if (!os) return;

  var copy = {
    macos: {
      label: "Download for macOS",
      hint: "On the release page, pick Nafaq_<version>_aarch64.dmg for Apple Silicon or _x64.dmg for Intel Macs."
    },
    windows: {
      label: "Download for Windows",
      hint: "On the release page, pick Nafaq_<version>_x64-setup.exe."
    },
    linux: {
      label: "Download for Linux",
      hint: "On the release page, pick the .AppImage, or the .deb / .rpm for your distro."
    },
    android: {
      label: "Download for Android",
      hint: "On the release page, pick nafaq-v<version>-universal-release.apk."
    },
    ios: {
      label: "Open Web App (PWA)",
      hint: "Runs on iPhone and iPad in Safari. Tap Share → Add to Home Screen to install."
    }
  }[os];

  var label = document.querySelector("[data-dl-label]");
  var hint = document.querySelector("[data-dl-hint]");
  var link = document.querySelector("[data-dl-link]");
  var pwaLink = document.querySelector("[data-pwa-link]");
  if (label) label.textContent = copy.label;
  if (hint) hint.textContent = copy.hint;
  if (os === "ios") {
    if (link) link.setAttribute("href", "./app/");
    if (pwaLink) pwaLink.hidden = true;
  }

  var rows = document.querySelectorAll('[data-os="' + os + '"]');
  for (var i = 0; i < rows.length; i++) {
    rows[i].setAttribute("data-current", "");
    var here = rows[i].querySelector(".dl__here");
    if (here) here.hidden = false;
  }
})();
