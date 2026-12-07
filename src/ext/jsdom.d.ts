// The panel bootstrap test runs the script in a window of its own; jsdom ships no types and only that test imports it.
declare module "jsdom" {
  export class JSDOM {
    constructor(html?: string, options?: { runScripts?: "dangerously" | "outside-only" });
    readonly window: unknown;
  }
}
