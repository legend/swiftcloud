import assert from "node:assert/strict";
import { request } from "node:http";
import test from "node:test";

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
	assert.equal((await ask("GET", "/")).status, 302);
	assert.equal((await ask("POST", "/a/b")).status, 405);
	assert.equal((await ask("GET", "//evil.test/x")).status, 200);
	server.close();
});
