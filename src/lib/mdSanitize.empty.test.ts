// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";

// DOMPurify can answer `null` for input it cannot parse (its typings say so since 3.5). The view must then show nothing.
vi.mock("dompurify", () => ({ default: () => ({ addHook: () => {}, sanitize: () => null }) }));

import { sanitizeMarkdown } from "./mdSanitize";

describe("sanitizeMarkdown when DOMPurify gives no result", () => {
  it("returns an empty fragment and no images", () => {
    const out = sanitizeMarkdown("<p>text</p><img src=x.png>");
    expect(out.fragment.childNodes).toHaveLength(0);
    expect(out.remoteImages).toBe(0);
    expect(out.localImages).toBe(0);
  });
});
