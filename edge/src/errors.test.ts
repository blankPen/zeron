import { describe, expect, it } from "vitest";
import {
  buildFtsQuery,
  computeFingerprint,
  normalizeMessageForFingerprint,
  primaryLocationFromStack,
  scrubText
} from "./errors";

describe("error scrubbing & fingerprinting", () => {
  it("scrubs home directory usernames and bearer/api tokens", () => {
    const raw =
      "failed at /Users/alice/dev/zeron/file.rs and /home/bob/.zeron/db and C:\\Users\\carol\\AppData with Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc1234567890 and ghp_secret1234567890";
    const scrubbed = scrubText(raw);
    expect(scrubbed).not.toContain("alice");
    expect(scrubbed).not.toContain("bob");
    expect(scrubbed).not.toContain("carol");
    expect(scrubbed).not.toContain("eyJhbGci");
    expect(scrubbed).not.toContain("ghp_secret");
    expect(scrubbed).toContain("/Users/<redacted>/dev/zeron/file.rs");
    expect(scrubbed).toContain("/home/<redacted>/.zeron/db");
    expect(scrubbed).toContain("C:\\Users\\<redacted>\\AppData");
    expect(scrubbed).toContain("Bearer <redacted>");
  });

  it("normalizes volatile values so identical crashes group together", () => {
    const a = normalizeMessageForFingerprint(
      "panic in chat 550e8400-e29b-41d4-a716-446655440000 at 0x7ff612345678\nsecond line"
    );
    const b = normalizeMessageForFingerprint(
      "panic in chat 11111111-2222-3333-4444-555555555555 at 0x104000abc\nother line"
    );
    expect(a).toBe(b);
    expect(a).toBe("panic in chat <uuid> at <hex>");
  });

  it("extracts primary app frame from Rust and Luau stacks", () => {
    const rust = `
   0: std::backtrace_rs::backtrace::trace
   1: zgx::compose::virtual_list
             at /Users/dev/.cargo/git/checkouts/zgx-123/e9055ac/crates/zgx/src/compose.rs:4715:29
`;
    expect(primaryLocationFromStack(rust)).toBe("crates/zgx/src/compose.rs:4715");

    const luau = `ui/screens/chat/transcript.luau:412: attempt to index nil with 'id'`;
    expect(primaryLocationFromStack(luau)).toBe("ui/screens/chat/transcript.luau:412");
  });

  it("groups same panic across column variations and checkout prefixes", () => {
    const fp1 = computeFingerprint(
      "panic",
      "desktop",
      "duplicate virtual list child key",
      "/Users/a/.cargo/git/checkouts/zgx/abc/crates/zgx/src/compose.rs:4715:29"
    );
    const fp2 = computeFingerprint(
      "panic",
      "desktop",
      "duplicate virtual list child key",
      "/home/b/.cargo/git/checkouts/zgx/def/crates/zgx/src/compose.rs:4715:30"
    );
    expect(fp1).toBe(fp2);
  });

  it("builds safe FTS5 queries from punctuation-heavy input", () => {
    expect(buildFtsQuery("")).toBeNull();
    expect(buildFtsQuery("   ")).toBeNull();
    expect(buildFtsQuery("duplicate virtual list")).toBe('"duplicate"* AND "virtual"* AND "list"*');
    expect(buildFtsQuery('compose.rs:4715 "alice@zeron.sh"')).toBe('"compose.rs:4715"* AND "alice@zeron.sh"*');
  });
});
