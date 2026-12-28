import assert from "node:assert/strict";
import { request } from "node:http";
import test from "node:test";

import { homepage } from "../src/home.js";
import { MISS_TTL, TTL } from "../src/index.js";
import { remembering, serve } from "../src/server.js";

const oembed = { title: "Glass Heart by Velvet Ghost", author_name: "Velvet Ghost" };

test("answers are remembered, failures aren't", async () => {
	let asked = 0;
	let status = 200;
	let clock = 0;
	const get = remembering(async () => (asked++, new Response("{}", { status })), () => clock);
	await Promise.all([get("a"), get("a")]);
	await get("a");
	assert.equal(asked, 1);
	clock = TTL * 1000;
	status = 404;
	assert.equal((await get("a")).status, 404);
	await get("a");
	assert.equal(asked, 2);
	clock += MISS_TTL * 1000;
	status = 503;
	await get("a");
	assert.equal((await get("a")).status, 503);
	assert.equal(asked, 4, "a failure is asked about again");
});

test("a flood of new links doesn't become one at SoundCloud", async () => {
	let asked = 0;
	const get = remembering(() => (asked++, new Promise(() => {})));
	const all = Array.from({ length: 40 }, (_, i) => get(`u${i}`).catch((e) => e.message));
	assert.equal(await all[39], "busy");
	assert.equal(asked, 16);
});

test("over HTTP: pages, HEAD, and its own address whatever the Host", async () => {
	const server = serve(async () => new Response(JSON.stringify(oembed))).listen(0, "127.0.0.1");
	await new Promise((done) => server.once("listening", done));
	const ask = (method, path) =>
		new Promise((done, fail) => {
			const r = request({ port: server.address().port, host: "127.0.0.1", method, path, headers: { host: "evil.test" } }, async (res) => {
				let body = "";
				for await (const c of res) body += c;
				done({ status: res.statusCode, headers: res.headers, body });
			});
			r.on("error", fail).end();
		});
	const page = await ask("GET", "/velvetghost/glass-heart");
	assert.equal(page.status, 200);
	assert.ok(page.body.includes('content="https://listen.sc/velvetghost/glass-heart"'));
	assert.ok(!page.body.includes("evil.test"));
	const head = await ask("HEAD", "/velvetghost/glass-heart");
	assert.deepEqual([head.status, head.body, head.headers["content-length"]], [200, "", page.headers["content-length"]]);
	const home = await ask("GET", "/");
	assert.match(home.headers["content-security-policy"], /script-src 'self'/);
	assert.ok(home.body.includes("<h1>"));
	assert.equal((await ask("POST", "/a/b")).status, 405);
	assert.equal((await ask("GET", "//evil.test/x")).status, 200);
	server.close();
});

test("the homepage's files are versioned and kept, and only those are served", async () => {
	const home = homepage();
	const get = (path) => home(new URL(path, "https://listen.sc"));
	const html = await (await get("/")).text();
	const named = [...html.matchAll(/(?:src|href)="(\/_\/[^"]+\.\w+(?:\?v=\w+)?)"/g)].map((m) => m[1]);
	assert.ok(named.length >= 5);
	for (const path of named) {
		const r = await get(path);
		assert.equal(r.status, 200, path);
		assert.match(r.headers.get("cache-control"), /immutable/, path);
	}
	const app = await (await get("/_/app.js")).text();
	assert.match(app, /from "\.\/sky\.js\?v=\w+"/);
	for (const path of ["/_/../src/server.js", "/_/nope", "/_/fonts/", "/_/index.html"]) assert.notEqual((await get(path))?.status, 200, path);
	assert.equal(await get("/someone/a-track"), null);
	// Every id the script looks up is on the page.
	for (const [, id] of app.matchAll(/\$\("([\w-]+)"\)/g)) assert.ok(html.includes(`id="${id}"`), id);
});

test("downloads go to the latest release's file, or its page", async () => {
	const names = ["SwiftCloud-9.0.0-macos.dmg", "SwiftCloud-9.0.0-macos.zip", "SwiftCloud-9.0.0-setup.exe", "SwiftCloud-9.0.0-setup-arm64.exe", "SwiftCloud-9.0.0-x86_64.AppImage", "swiftcloud_9.0.0_amd64.deb", "swiftcloud_9.0.0_arm64.deb"];
	let asked = 0;
	const home = homepage(async () => (asked++, new Response(JSON.stringify({ assets: names.map((name) => ({ name, browser_download_url: `https://x.test/${name}` })) }))));
	const to = async (system, from = home) => (await from(new URL(`https://listen.sc/_/download/${system}`))).headers.get("location");
	assert.equal(await to("mac"), "https://x.test/SwiftCloud-9.0.0-macos.dmg");
	assert.equal(await to("windows"), "https://x.test/SwiftCloud-9.0.0-setup.exe");
	assert.equal(await to("windows-arm"), "https://x.test/SwiftCloud-9.0.0-setup-arm64.exe");
	assert.equal(await to("linux"), "https://x.test/SwiftCloud-9.0.0-x86_64.AppImage");
	assert.equal(await to("deb"), "https://x.test/swiftcloud_9.0.0_amd64.deb");
	assert.equal(asked, 1);
	const down = homepage(async () => new Response("", { status: 403 }));
	assert.equal(await to("mac", down), "https://github.com/legend/swiftcloud/releases/latest");
	assert.equal((await home(new URL("https://listen.sc/_/download/constructor"))).status, 404);
});
