import { buildApp } from "./appBuild";

export default async function globalSetup(): Promise<() => void> {
  return buildApp();
}
