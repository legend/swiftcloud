// The homepage (home/): listen.sc/ and its files under /_/, which no SoundCloud address
// starts with. Read once at the start; `/_/download/<system>` goes to the latest release's file.
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";

const DIR = new URL("../home/", import.meta.url);
const RELEASES = "https://github.com/legend/swiftcloud/releases/latest";
const LATEST = "https://api.github.com/repos/legend/swiftcloud/releases/latest";
const TYPES = { html: "text/html; charset=utf-8", css: "text/css; charset=utf-8", js: "text/javascript; charset=utf-8", png: "image/png", woff2: "font/woff2" };
const ASSETS = {
	mac: /-macos\.dmg$/,
	windows: /-setup\.exe$/,
	"windows-arm": /-setup-arm64\.exe$/,
	linux: /-x86_64\.AppImage$/,
	deb: /_amd64\.deb$/,
};
/** The page runs only its own files; covers come from SoundCloud's image host. */
const POLICY =
	"default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; img-src 'self' https://*.sndcdn.com; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

function load(dir = DIR, at = "") {
	const files = new Map();
	for (const e of readdirSync(dir, { withFileTypes: true })) {
		if (e.isDirectory()) for (const [k, v] of load(new URL(`${e.name}/`, dir), `${at}${e.name}/`)) files.set(k, v);
		else {
			const type = TYPES[e.name.split(".").pop()];
			if (type) files.set(at + e.name, { type, body: readFileSync(new URL(e.name, dir)) });
		}
	}
	return files;
}

export function homepage(fetcher = fetch, now = Date.now) {
	const files = load();
	// One version for all of them, in their addresses: an update is seen at once, and the rest
	// of the time nothing is asked for twice.
	const hash = createHash("sha256");
	for (const name of [...files.keys()].sort()) hash.update(name).update(files.get(name).body);
	const version = hash.digest("hex").slice(0, 10);
	const versioned = (text) => text.replace(/(["(])(\/_\/|\.\/)([\w\-/]+\.(?:css|js|png|woff2))(["')])/g, (_, a, dir, f, z) => `${a}${dir}${f}?v=${version}${z}`);
	for (const f of files.values()) if (/html|css|javascript/.test(f.type)) f.body = Buffer.from(versioned(f.body.toString()));

	let latest = { until: 0, assets: [] };
	async function download(system) {
		if (latest.until <= now()) {
			let assets = latest.assets;
			try {
				const r = await fetcher(LATEST, { signal: AbortSignal.timeout(4000), headers: { accept: "application/vnd.github+json", "user-agent": "listen.sc" } });
				if (r.ok) assets = (await r.json()).assets.map((a) => ({ name: a.name, url: a.browser_download_url }));
			} catch {}
			latest = { until: now() + (assets.length ? 600_000 : 60_000), assets };
		}
		return latest.assets.find((a) => ASSETS[system].test(a.name))?.url ?? RELEASES;
	}

	/** The answer for `path`, or null when it isn't the homepage's. */
	return async ({ pathname, searchParams }) => {
		if (pathname !== "/" && !pathname.startsWith("/_/")) return null;
		const system = /^\/_\/download\/([\w-]+)$/.exec(pathname)?.[1];
		if (system && Object.hasOwn(ASSETS, system)) {
			return new Response(null, { status: 302, headers: { location: await download(system), "cache-control": "no-store" } });
		}
		const name = pathname === "/" ? "index.html" : pathname.slice(3);
		const file = pathname === "/_/index.html" ? undefined : files.get(name);
		if (!file) return new Response("Not found.", { status: 404, headers: { "content-type": "text/plain" } });
		const fixed = searchParams.get("v") === version;
		return new Response(file.body, {
			headers: {
				"content-type": file.type,
				"cache-control": fixed ? "public, max-age=31536000, immutable" : "public, max-age=300",
				"x-content-type-options": "nosniff",
				"referrer-policy": "strict-origin-when-cross-origin",
				...(pathname === "/" ? { "content-security-policy": POLICY } : {}),
			},
		});
	};
}
