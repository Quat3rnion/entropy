// Run with `node --test crates/desktop/tests/ssh_setup.mjs` after web/npm ci.
// Isolated desktop assets only: the panel and controller are not involved.
import { createRequire } from "node:module";
import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { once } from "node:events";
const { chromium } = createRequire(new URL("../../../web/package.json", import.meta.url))("playwright-core");

test("setup requires an explicit user choice for each key and host pin", async t => {
  const server = createServer(async (req, res) => {
    if (!["/ssh.html", "/ssh.js", "/setup.css", "/ssh.css"].includes(req.url)) {
      res.writeHead(204).end();
      return;
    }
    const type = { js: "application/javascript", html: "text/html", css: "text/css" }[req.url.split(".").pop()];
    res.writeHead(200, { "Content-Type": `${type}; charset=utf-8` });
    res.end(await readFile(new URL(`../empty${req.url}`, import.meta.url)));
  });
  server.listen(0, "127.0.0.1");
  t.after(() => server.close());
  await once(server, "listening");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  for (const width of [520, 360]) {
    const page = await browser.newPage({ viewport: { width, height: 650 } });
    const errors = [];
    page.on("pageerror", e => errors.push(e.message));
    page.on("console", msg => { if (msg.type() === "error") errors.push(msg.text()); });
    const prior = width === 520 ? { directory: "/local/old", ssh_location: null }
      : {directory: null, ssh_location: { profile_id: "old", directory: "/srv/old" }};
    await page.addInitScript(prior => {
      const candidate = { fingerprint: "SHA256:" + "a".repeat(43) };
      const profile = { id: "sshprof-1", project_id: "p", alias: "build", address: "build.example", port: 22, user: "ops" };
      window.calls = [];
      window.__TAURI_INTERNALS__ = { async invoke(command, { action, input }) {
        if (command !== "ssh_request") throw new Error();
        window.calls.push({ action, input });
        return {
          projects: [{ id: "p", name: "Build tools", ...prior }], profiles: [],
          keys: ["installed"], agents: [], create: profile,
          scan: { ...profile, candidate }, confirm: { ...profile, pin: candidate },
          provision: null, browse: { directory: "/srv/new", checkout: true, folders: [] },
          location: { profile_id: profile.id, directory: "/srv/new" },
        }[action];
      } };
    }, prior);
    await page.goto(`http://127.0.0.1:${server.address().port}/ssh.html`);
    const button = name => page.getByRole("button", { name });
    await button("Build tools").waitFor();
    await page.keyboard.press("Tab");
    await page.keyboard.press("Tab");
    await page.keyboard.press("Enter");
    await button("New connection").click();
    await button("installed").click();
    await button("Connect directly").click();
    await page.getByLabel("Alias").fill("build");
    await page.getByLabel("Host name").fill("build.example");
    await page.getByLabel("SSH user").fill("ops");
    await button("Save connection").click();
    await button("Scan host key").click();
    await button("Fingerprints match").waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    assert.equal(await page.evaluate(() => window.calls.at(-1).action), "scan");
    if (process.env.SSH_SCREENSHOTS) await page.screenshot({ path: `${process.env.SSH_SCREENSHOTS}/ssh-${width}.png` });
    await button("Fingerprints match").click();
    await page.getByText("Host key pinned").waitFor();
    assert.deepEqual(await page.evaluate(() => window.calls.at(-1)), {
      action: "confirm", input: { project: "p", profile: "sshprof-1", fingerprint: "SHA256:" + "a".repeat(43) },
    });
    await button("Set up checkout").click({ timeout: 1500 });
    await button("Approve helper installation").click();
    await button("Browse remote folders").click();
    await button("Review this checkout").click();
    const review = await page.locator("#step").innerText();
    assert.ok(review.includes(`Current local folder: ${prior.directory ?? "None"}`));
    assert.ok(review.includes(`Current SSH checkout: ${prior.ssh_location ? "old · /srv/old" : "None"}`));
    if (process.env.SSH_SCREENSHOTS) await page.screenshot({ path: `${process.env.SSH_SCREENSHOTS}/review-${width}.png` });
    assert.equal(await page.evaluate(() => window.calls.at(-1).action), "browse");
    await button("Approve checkout change").click();
    await page.getByText("Checkout changed").waitFor();
    assert.deepEqual(await page.evaluate(() => window.calls.at(-1)), {
      action: "location", input: { project: "p", profile: "sshprof-1", approved: true,
        directory: "/srv/new", expected_ssh_location: prior.ssh_location, expected_directory: prior.directory },
    });
    assert.deepEqual(errors, []);
    await page.close();
  }
});
