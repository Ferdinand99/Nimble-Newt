// A DNS sink for the end-to-end checks: a listener on 127.0.0.1:53 that records every name that is looked up and answers
// 127.0.0.1, so a leak by hostname (a resource hint, a prefetch, a link) shows up even though every other sink listens on a
// numeric address. It needs the resolver to point at it (`nameserver 127.0.0.1` in /etc/resolv.conf) and the right to bind
// port 53, which CI arranges (see .github/workflows/ci.yml) and the build container is root for. Where it cannot be
// started the checks that need it are skipped, except in CI, where they fail.
//
// It runs once, in the global setup; the workers read its log, so every test uses names of its own.

import dgram from "node:dgram";
import { appendFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const LOG = "NN_E2E_DNS_LOG";

/** Starts the sink; returns what stops it again. Tells the workers through the environment whether it is there. */
export async function startDnsSink(): Promise<() => void> {
  const dir = mkdtempSync(join(tmpdir(), "nn-dns-"));
  const log = join(dir, "queries.log");
  writeFileSync(log, "");
  const socket = dgram.createSocket("udp4");
  socket.on("message", (msg, rinfo) => {
    try {
      let i = 12;
      const labels: string[] = [];
      while (msg[i]) {
        labels.push(msg.subarray(i + 1, i + 1 + msg[i]).toString());
        i += msg[i] + 1;
      }
      const type = msg.readUInt16BE(i + 1);
      appendFileSync(log, `${labels.join(".").toLowerCase()} ${type}\n`);
      const question = msg.subarray(12, i + 5);
      const header = Buffer.from(msg.subarray(0, 12));
      header[2] = 0x81;
      header[3] = 0x80;
      header.writeUInt16BE(1, 4);
      header.writeUInt16BE(type === 1 ? 1 : 0, 6);
      header.writeUInt16BE(0, 8);
      header.writeUInt16BE(0, 10);
      const answer = type === 1 ? Buffer.from([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 5, 0, 4, 127, 0, 0, 1]) : Buffer.alloc(0);
      socket.send(Buffer.concat([header, question, answer]), rinfo.port, rinfo.address);
    } catch {
      /* a malformed packet is not a lookup */
    }
  });
  const bound = await new Promise<boolean>((resolve) => {
    socket.once("error", () => resolve(false));
    socket.bind(53, "127.0.0.1", () => resolve(true));
  });
  process.env.NN_E2E_DNS = bound ? "1" : "0";
  process.env[LOG] = log;
  return () => {
    if (bound) socket.close();
    rmSync(dir, { recursive: true, force: true });
  };
}

/** Whether the sink is listening for this run. */
export const dnsAvailable = (): boolean => process.env.NN_E2E_DNS === "1";

/** The names looked up so far that contain `part` (a name of the test's own), as "name type". */
export function dnsQueries(part: string): string[] {
  const file = process.env[LOG];
  if (!file) return [];
  return readFileSync(file, "utf8").split("\n").filter((l) => l.includes(part));
}
