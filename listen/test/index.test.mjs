// node --test listen/test/   (LIVE=1 also asks SoundCloud's oEmbed for a real track)
import assert from "node:assert/strict";
import test from "node:test";

import { describe, handle, soundcloudPath } from "../src/index.js";

const ORIGIN = "https://listen.sc";
const oembed = {
	title: 'Glass Heart (prod. "x" <y>) by Velvet Ghost',
	author_name: "Velvet Ghost",
	author_url: "https://soundcloud.com/velvetghost",
	thumbnail_url: "https://i1.sndcdn.com/artworks-abc-t500x500.jpg",
};
const fake = (status, body) => async (url) => {
	fake.last = url;
	return new Response(JSON.stringify(body), { status });
};
const get = (path, fetcher) => handle(new Request(ORIGIN + path), fetcher);

test("paths are SoundCloud's, nothing else", () => {
	assert.equal(soundcloudPath("/someone/glass-heart"), "someone/glass-heart");
	assert.equal(soundcloudPath("/someone/sets/mix/s-AbC123/"), "someone/sets/mix/s-AbC123");
	assert.equal(soundcloudPath("/%2e%2e/etc"), null);
	assert.equal(soundcloudPath("/a/<script>"), null);
	assert.equal(soundcloudPath("/%E0%A4%A"), null);
	assert.equal(soundcloudPath("/"), null);
});

test("a track's page carries its title, uploader and art, escaped", async () => {
	const r = await get("/velvetghost/glass-heart?si=tracking", fake(200, oembed));
	assert.equal(r.status, 200);
	assert.match(fake.last, /url=https%3A%2F%2Fsoundcloud\.com%2Fvelvetghost%2Fglass-heart$/);
	const html = await r.text();
	assert.ok(html.includes('<meta property="og:title" content="Glass Heart (prod. &quot;x&quot; &lt;y&gt;)">'));
	assert.ok(html.includes('content="Velvet Ghost · Listen in SwiftCloud"'));
	assert.ok(html.includes('<meta property="og:image" content="https://i1.sndcdn.com/artworks-abc-t500x500.jpg">'));
	assert.ok(html.includes('<meta name="twitter:card" content="summary_large_image">'));
	assert.ok(html.includes('<meta property="og:url" content="https://listen.sc/velvetghost/glass-heart">'));
	assert.ok(html.includes('href="swiftcloud://open?url=https%3A%2F%2Fsoundcloud.com%2Fvelvetghost%2Fglass-heart"'));
	assert.ok(html.includes('id="web" href="https://soundcloud.com/velvetghost/glass-heart"'));
	assert.ok(!html.includes("<y>"), "nothing from SoundCloud goes in unescaped");
});

test("Discord's oEmbed: the uploader line and SwiftCloud as the site", async () => {
	const r = await get(`/oembed?url=${encodeURIComponent(`${ORIGIN}/velvetghost/glass-heart`)}`, fake(200, oembed));
	const d = await r.json();
	assert.deepEqual(
		[d.title, d.author_name, d.author_url, d.provider_name],
		['Glass Heart (prod. "x" <y>)', "Velvet Ghost", "https://listen.sc/velvetghost", "SwiftCloud"],
	);
	assert.equal((await get(`/oembed?url=${encodeURIComponent("https://evil.example/a/b")}`, fake(200, oembed))).status, 404);
});

test("a gone or private track still opens, with a plain card", async () => {
	const r = await get("/someone/deleted", fake(404, {}));
	assert.equal(r.status, 200);
	assert.equal(r.headers.get("cache-control"), "public, max-age=60", "asked again soon");
	const html = await r.text();
	assert.ok(html.includes('content="Open in SwiftCloud"'));
	assert.ok(html.includes('<meta name="twitter:card" content="summary">'));
	assert.equal(await describe("x/y", async () => { throw new Error("offline"); }), null);
});

test("the rest", async () => {
	assert.equal((await get("/", fake(200, oembed))).status, 302);
	assert.equal((await get("/a/<b>", fake(200, oembed))).status, 404);
	assert.match(await (await get("/robots.txt", fake(200, oembed))).text(), /^User-agent: \*\nAllow: \/\n$/);
	assert.equal((await handle(new Request(`${ORIGIN}/a/b`, { method: "POST" }), fake(200, oembed))).status, 405);
});

test("live: SoundCloud's oEmbed", { skip: !process.env.LIVE }, async () => {
	const m = await describe("strandedexclusives/destroy-lonely-main-thing-prod-f1lthy");
	assert.equal(m.title, "destroy lonely - main thing (prod. f1lthy)");
	assert.equal(m.author, "Stranded Exclusives");
	assert.equal(m.authorPath, "strandedexclusives");
	assert.match(m.image, /^https:\/\/i\d\.sndcdn\.com\/.+t500x500\.jpg$/);
});
