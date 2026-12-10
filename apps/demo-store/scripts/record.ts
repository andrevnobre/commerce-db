// npm run record -- [<product>] [<out.gif>]: records the side-by-side page
// changing one price, as a GIF (docs/images/side-by-side.gif by default).
//
// Starts Chrome headless ($CHROME, or Google Chrome's usual place on macOS
// and Linux), drives it over the DevTools protocol — Node's own WebSocket,
// nothing to install — and turns the screencast's frames into a GIF with
// ffmpeg, each frame held as long as it was on screen. Needs the demo
// running (side-by-side.sh) on $DEMO_URL, http://localhost:3000 by default.

import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const product = process.argv[2] ?? "camiseta-gola-v";
const out = resolve(process.argv[3] ?? join(import.meta.dirname, "../../../docs/images/side-by-side.gif"));
const base = process.env.DEMO_URL ?? "http://localhost:3000";
const [width, height] = [1280, 820];

const chrome =
  process.env.CHROME ??
  [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
  ].find((path) => existsSync(path));
if (!chrome) throw new Error("no Chrome found: set $CHROME");

const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const profile = await mkdtemp(join(tmpdir(), "record-"));
const browser = spawn(chrome, [
  "--headless=new",
  "--remote-debugging-port=0",
  `--user-data-dir=${profile}`,
  `--window-size=${width},${height}`,
  "--force-dark-mode",
  "--hide-scrollbars",
  "about:blank",
]);

try {
  // Chrome says where its DevTools endpoint is on stderr.
  const endpoint = await new Promise<string>((found, failed) => {
    let text = "";
    browser.stderr.on("data", (chunk: Buffer) => {
      text += chunk.toString();
      const match = /DevTools listening on (ws:\S+)/.exec(text);
      if (match) found(match[1]!);
    });
    browser.on("exit", () => failed(new Error(`Chrome exited: ${text}`)));
  });
  const targets = (await (await fetch(endpoint.replace(/^ws/, "http").replace(/\/devtools.*/, "/json"))).json()) as {
    type: string;
    webSocketDebuggerUrl: string;
  }[];
  const page = targets.find((t) => t.type === "page")!;

  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((open) => socket.addEventListener("open", open, { once: true }));
  let id = 0;
  const pending = new Map<number, (result: unknown) => void>();
  const frames: { data: string; at: number }[] = [];
  socket.addEventListener("message", (event) => {
    const message = JSON.parse(String(event.data));
    if (message.id !== undefined) pending.get(message.id)?.(message.result);
    if (message.method === "Page.screencastFrame") {
      frames.push({ data: message.params.data, at: message.params.metadata.timestamp });
      send("Page.screencastFrameAck", { sessionId: message.params.sessionId });
    }
  });
  const send = (method: string, params: object = {}) =>
    new Promise<unknown>((done) => {
      pending.set(++id, done);
      socket.send(JSON.stringify({ id, method, params }));
    });

  await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
  await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
  await send("Page.enable");
  await send("Page.navigate", { url: `${base}/side-by-side?p=${encodeURIComponent(product)}` });
  await sleep(3000); // loaded, and the first readings in
  // Next's dev-mode badge is not part of the page.
  await send("Runtime.evaluate", {
    expression: "document.head.insertAdjacentHTML('beforeend', '<style>nextjs-portal{display:none}</style>')",
  });
  await send("Page.startScreencast", { format: "png", everyNthFrame: 1 });
  await sleep(1500);
  await send("Runtime.evaluate", { expression: "document.querySelector('form.sbs-controls').requestSubmit()" });
  await sleep(4000);
  await send("Page.stopScreencast");
  socket.close();
  if (frames.length < 2) throw new Error(`only ${frames.length} frames`);

  // Each frame shown until the next one; the last held two seconds.
  const dir = await mkdtemp(join(tmpdir(), "frames-"));
  const list: string[] = [];
  for (const [n, frame] of frames.entries()) {
    const file = join(dir, `${String(n).padStart(5, "0")}.png`);
    await writeFile(file, Buffer.from(frame.data, "base64"));
    const next = frames[n + 1]?.at ?? frame.at + 2;
    list.push(`file '${file}'`, `duration ${Math.max(0.02, next - frame.at).toFixed(3)}`);
  }
  list.push(`file '${join(dir, `${String(frames.length - 1).padStart(5, "0")}.png`)}'`);
  await writeFile(join(dir, "list.txt"), list.join("\n") + "\n");
  await new Promise<void>((done, failed) => {
    const ffmpeg = spawn(
      "ffmpeg",
      [
        "-y",
        "-loglevel",
        "error",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
        join(dir, "list.txt"),
        "-vf",
        "fps=20,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=none",
        out,
      ],
      { stdio: "inherit" },
    );
    ffmpeg.on("exit", (code) => (code === 0 ? done() : failed(new Error(`ffmpeg exited with ${code}`))));
  });
  await rm(dir, { recursive: true });
  console.log(`${frames.length} frames → ${out}`);
} finally {
  const exited = new Promise((done) => browser.once("exit", done));
  browser.kill();
  await exited;
  await rm(profile, { recursive: true, force: true, maxRetries: 5 });
}
