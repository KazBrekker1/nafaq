import { describe, expect, it } from "vitest";
import {
  formatCallDuration,
  formatDateDivider,
  formatMegabytes,
  formatMessagePreview,
  formatRelativeTime,
  formatTime,
  formatVoiceDuration,
  shortNodeId,
} from "./format";

describe("formatRelativeTime", () => {
  const now = new Date(2026, 2, 10, 12, 0).getTime();

  it("uses now / minutes / clock time / date as the message ages", () => {
    expect(formatRelativeTime(now - 30_000, now)).toBe("now");
    expect(formatRelativeTime(now - 5 * 60_000, now)).toBe("5m");
    const threeHoursAgo = now - 3 * 3_600_000;
    expect(formatRelativeTime(threeHoursAgo, now)).toBe(formatTime(threeHoursAgo));
    const lastWeek = now - 7 * 86_400_000;
    expect(formatRelativeTime(lastWeek, now)).toBe(
      new Date(lastWeek).toLocaleDateString([], { month: "short", day: "numeric" }),
    );
  });
});

describe("formatMegabytes", () => {
  it("shows one decimal of MB, including zero", () => {
    expect(formatMegabytes(0)).toBe("0.0 MB");
    expect(formatMegabytes(12.5 * 1024 * 1024)).toBe("12.5 MB");
  });
});

describe("formatDateDivider", () => {
  const now = new Date(2026, 2, 10, 12, 0).getTime();

  it("formats Today, Yesterday, and older dates", () => {
    expect(formatDateDivider(new Date(2026, 2, 10, 8, 0).getTime(), now)).toBe("Today");
    expect(formatDateDivider(new Date(2026, 2, 9, 23, 0).getTime(), now)).toBe("Yesterday");
    const earlier = new Date(2026, 1, 14, 10, 0).getTime();
    expect(formatDateDivider(earlier, now)).toBe(new Date(earlier).toLocaleDateString([], { month: "short", day: "numeric" }));
  });
});

describe("formatCallDuration & formatVoiceDuration", () => {
  it("formats call and voice durations compactly", () => {
    expect(formatCallDuration(45)).toBe("45s");
    expect(formatCallDuration(252)).toBe("4m 12s");
    expect(formatCallDuration(3720)).toBe("1h 2m");
    expect(formatVoiceDuration(0)).toBe("0:00");
    expect(formatVoiceDuration(12_400)).toBe("0:12");
    expect(formatVoiceDuration(65_000)).toBe("1:05");
  });
});

describe("shortNodeId & formatMessagePreview", () => {
  it("formats short node IDs and message previews", () => {
    expect(shortNodeId("abcd1234567890ef")).toBe("ABCD…90EF");
    expect(formatMessagePreview({ kind: "voice" })).toBe("[Voice note]");
    expect(formatMessagePreview({ kind: "file", fileName: "doc.pdf" })).toBe("[File] doc.pdf");
    expect(formatMessagePreview({ kind: "file" })).toBe("[File] file");
    expect(formatMessagePreview({ kind: "text", content: "  hello   world  " })).toBe("hello world");
    expect(formatMessagePreview({ kind: "text", content: "abcdefghij" }, 5)).toBe("abcde…");
  });
});
