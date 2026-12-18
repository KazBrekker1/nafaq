import { describe, expect, it } from "vitest";
import { linkifyText } from "./linkify";

describe("linkifyText", () => {
  it("returns plain text segment when no URLs exist", () => {
    expect(linkifyText("hello world")).toEqual([{ type: "text", value: "hello world" }]);
    expect(linkifyText("")).toEqual([]);
  });

  it("splits http and https URLs and strips trailing punctuation", () => {
    expect(linkifyText("See https://example.com/path, and http://nafaq.app.")).toEqual([
      { type: "text", value: "See " },
      { type: "link", value: "https://example.com/path" },
      { type: "text", value: ", and " },
      { type: "link", value: "http://nafaq.app" },
      { type: "text", value: "." },
    ]);
  });

  it("preserves balanced parentheses in URLs", () => {
    expect(linkifyText("(https://en.wikipedia.org/wiki/Rust_(programming_language))")).toEqual([
      { type: "text", value: "(" },
      { type: "link", value: "https://en.wikipedia.org/wiki/Rust_(programming_language)" },
      { type: "text", value: ")" },
    ]);
  });

  it("ignores non-http schemes", () => {
    expect(linkifyText("javascript:alert(1) ftp://files.example.com")).toEqual([
      { type: "text", value: "javascript:alert(1) ftp://files.example.com" },
    ]);
  });
});
