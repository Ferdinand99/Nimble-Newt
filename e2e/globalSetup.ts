import { buildApp } from "./appBuild";
import { startDnsSink } from "./dnsSink";

export default async function globalSetup(): Promise<() => void> {
  const stopDns = await startDnsSink();
  const removeApp = await buildApp();
  return () => {
    stopDns();
    removeApp();
  };
}
