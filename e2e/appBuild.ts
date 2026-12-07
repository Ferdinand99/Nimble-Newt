// The app, built once for every spec that needs the real front end (see globalSetup.ts), so the specs do not each run a Vite build
// next to the timing checks of the others.
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";

const root = fileURLToPath(new URL("..", import.meta.url));
const ENV = "NN_E2E_DIST";

/** Builds the front end into a new folder and tells the workers where it is. Returns what takes the folder away again. */
export async function buildApp(): Promise<() => void> {
  const dir = mkdtempSync(join(tmpdir(), "nn-e2e-"));
  await build({ root, configFile: join(root, "vite.config.ts"), logLevel: "error", build: { outDir: dir, emptyOutDir: true } });
  process.env[ENV] = dir;
  return () => rmSync(dir, { recursive: true, force: true });
}

/** The folder of the build the global setup made. */
export function appDist(): string {
  const dir = process.env[ENV];
  if (!dir) throw new Error(`${ENV} is not set: the app is built by e2e/globalSetup.ts, run the specs with Playwright`);
  return dir;
}
