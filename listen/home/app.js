// The page is a track: a waveform along the bottom is its scroll bar, the sky its time of
// day, and what it shows off works.
import { Cloudling } from "./cloudling.js";
import { BAYER, cover, random, Sky } from "./sky.js";
import { Sound, SONGS } from "./sound.js";

const $ = (id) => document.getElementById(id);
const all = (q, from = document) => [...from.querySelectorAll(q)];
const make = (tag, props = {}, ...children) => {
	const e = Object.assign(document.createElement(tag), props);
	e.append(...children);
	return e;
};
const icon = (name) => {
	const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
	const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
	use.setAttribute("href", `#i-${name}`);
	svg.append(use);
	return svg;
};
const clock = (s) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));
const still = matchMedia("(prefers-reduced-motion: reduce)");
const css = (name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();

const sound = new Sound();
const sky = new Sky($("sky"));
const songCover = (canvas, i) => cover(canvas, SONGS[i].art, i + 3);
const art = (i) => {
	const c = make("canvas", { className: "art" });
	songCover(c, i);
	return c;
};
const two = (title, artist) => make("div", { className: "two" }, make("b", { textContent: title }), make("span", { textContent: artist }));

/** Bars on a canvas, orange up to `to`. */
function bars(canvas, heights, to, step = 5) {
	const { clientWidth: w, clientHeight: h } = canvas;
	if (!w) return;
	const dpr = Math.min(2, devicePixelRatio || 1);
	if (canvas.width !== Math.round(w * dpr)) canvas.width = Math.round(w * dpr);
	if (canvas.height !== Math.round(h * dpr)) canvas.height = Math.round(h * dpr);
	const ctx = canvas.getContext("2d");
	ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
	ctx.clearRect(0, 0, w, h);
	const n = Math.floor(w / step);
	const [played, rest] = [css("--orange"), css("--wave")];
	for (let i = 0; i < n; i++) {
		const v = heights((i + 0.5) / n);
		const tall = Math.max(2, Math.round((v * h) / 2) * 2);
		ctx.fillStyle = (i + 0.5) / n <= to ? played : rest;
		ctx.fillRect(i * step, (h - tall) / 2, step - 2, tall);
	}
}

/* ---- The page's track ---- */

const root = document.documentElement;
const stops = all(".stop");
const says = all("[data-say]");
const track = $("track");
const rider = $("rider");
const bubble = $("bubble");
let marks = [];
let spots = [];

const pageMax = () => Math.max(1, root.scrollHeight - innerHeight);
const topOf = (e) => e.getBoundingClientRect().top + scrollY;

function measure() {
	const max = pageMax();
	marks = stops.map((s) => (s === stops[0] ? 0 : clamp(topOf(s) / max, 0, 1)));
	spots = says.map(topOf);
	all("a", track).forEach((a, i) => (a.style.left = `${marks[i] * 100}%`));
	follow();
}

// A phrase per stop: louder in its middle, a breath between two.
const noise = Array.from({ length: 512 }, random(7));
function pageWave(x) {
	let i = marks.length - 1;
	while (i > 0 && marks[i] > x) i--;
	const from = marks[i] ?? 0;
	const long = (marks[i + 1] ?? 1.02) - from || 0.02;
	const k = clamp((x - from) / long, 0, 1);
	return clamp((0.24 + 0.62 * Math.sin(Math.PI * k) ** 0.7) * (0.55 + 0.6 * noise[Math.floor(x * 509)]), 0.1, 1);
}

for (const s of stops) {
	const a = make("a", { href: `#${s.id}` }, make("span", { textContent: s.dataset.name }));
	track.insertBefore(a, rider);
}

let stopNow = -1;
let sayNow = -1;
let hush;
function say(text) {
	bubble.textContent = text;
	bubble.classList.add("up");
	clearTimeout(hush);
	hush = setTimeout(() => bubble.classList.remove("up"), 4200);
}

function follow() {
	const y = scrollY;
	const h = innerHeight;
	const at = clamp(y / pageMax(), 0, 1);
	const middle = y + h / 2;

	// Morning to golden hour until the dusk, sunset through it, night after.
	const dusk = $("dusk");
	const from = topOf(dusk);
	const to = from + dusk.offsetHeight;
	const end = pageMax() + h / 2;
	let time;
	if (middle < from) time = 0.42 * clamp((middle - h / 2) / (from - h / 2), 0, 1);
	else if (middle < to) time = 0.42 + 0.3 * ((middle - from) / (to - from));
	else time = 0.72 + 0.28 * clamp((middle - to) / (end - to), 0, 1);
	sky.set({ time, scroll: y, bank: clamp((y - pageMax() + h * 0.8) / (h * 0.8), 0, 1) });
	const night = time > 0.56;
	if (night !== root.classList.contains("night")) {
		root.classList.toggle("night", night);
		document.querySelector('meta[name="theme-color"]').content = night ? "#0a0e31" : "#69b0fa";
		repaint();
	}

	rider.style.left = `${at * 100}%`;
	rider.style.setProperty("--at", at.toFixed(3));
	bubble.style.setProperty("--lean", `${-12 - at * 76}%`);
	bars($("wave"), pageWave, at);
	all("a", track).forEach((a, i) => a.classList.toggle("past", marks[i] <= at + 0.002));

	let i = 0;
	while (i < stops.length - 1 && topOf(stops[i + 1]) < y + h * 0.5) i++;
	if (i !== stopNow) {
		stopNow = i;
		$("where").textContent = stops[i].dataset.name;
	}
	let s = 0;
	while (s < spots.length - 1 && spots[s + 1] < y + h * 0.5) s++;
	if (s !== sayNow) {
		sayNow = s;
		say(says[s].dataset.say);
	}
	const last = stops.at(-1);
	riders.at(1).set(stops[stopNow] === last ? "asleep" : mood);
}

const scrubTo = (e) => {
	const r = track.getBoundingClientRect();
	scrollTo({ top: clamp((e.clientX - r.left) / r.width, 0, 1) * pageMax(), behavior: "instant" });
};
track.addEventListener("pointerdown", (e) => {
	if (e.target.closest("a") || e.button) return;
	track.setPointerCapture(e.pointerId);
	track.classList.add("scrubbing");
	scrubTo(e);
});
track.addEventListener("pointermove", (e) => track.hasPointerCapture(e.pointerId) && scrubTo(e));
for (const end of ["pointerup", "pointercancel"]) track.addEventListener(end, () => track.classList.remove("scrubbing"));

/* ---- The clouds with headphones ---- */

const riders = all("[data-cloudling]").map((c) => {
	const one = new Cloudling(c);
	one.canvas.dataset.cloudling && one.set(c.dataset.cloudling);
	return one;
});
// In the page's order: on the window, asleep at the end, on the waveform.
const [perched, , riding] = riders;
riders.splice(0, riders.length, perched, riding);
let mood = "awake";
function feel(next) {
	mood = next;
	perched.set(next);
	if (stops[stopNow] !== stops.at(-1)) riding.set(next);
}
setInterval(() => {
	if (sound.playing || still.matches || document.hidden) return;
	feel("blink");
	setTimeout(() => feel("awake"), 140);
}, 3700);

/* ---- The player ---- */

const songWaves = SONGS.map((_, i) => {
	const r = Array.from({ length: 256 }, random(40 + i));
	return (x) => clamp((0.35 + 0.45 * Math.abs(Math.sin(x * (9 + i * 2) + i))) * (0.5 + 0.7 * r[Math.floor(x * 255)]) * Math.min(1, x * 14 + 0.25, (1 - x) * 14 + 0.25), 0.08, 1);
});
const rows = SONGS.map((s, i) => {
	const like = make("button", { type: "button", className: "like" }, icon("heart"));
	like.setAttribute("aria-label", `Like ${s.title}`);
	like.setAttribute("aria-pressed", "true");
	like.onclick = () => like.setAttribute("aria-pressed", String(like.getAttribute("aria-pressed") !== "true"));
	const song = make("button", { type: "button", className: "song" }, art(i), two(s.title, s.artist), make("time", { textContent: clock(s.seconds) }));
	song.onclick = () => (sound.song === i && sound.playing ? sound.pause() : sound.play(i));
	const li = make("li", {}, song, like);
	$("songs").append(li);
	return li;
});
$("shuffle").onclick = () => {
	let i;
	do i = Math.floor(Math.random() * SONGS.length);
	while (i === sound.song);
	sound.play(i);
};
for (const b of all("[data-toggle]")) b.addEventListener("click", () => sound.toggle());
for (const b of all("[data-skip]")) b.addEventListener("click", () => sound.skip(Number(b.dataset.skip)));

const wave = $("deck-wave");
const seek = (e) => {
	const r = wave.getBoundingClientRect();
	sound.seek((e.clientX - r.left) / r.width);
};
wave.addEventListener("pointerdown", (e) => {
	wave.setPointerCapture(e.pointerId);
	seek(e);
});
wave.addEventListener("pointermove", (e) => wave.hasPointerCapture(e.pointerId) && seek(e));
wave.addEventListener("keydown", (e) => {
	const by = { ArrowRight: 0.05, ArrowUp: 0.05, ArrowLeft: -0.05, ArrowDown: -0.05 }[e.key];
	if (!by) return;
	e.preventDefault();
	sound.seek(sound.position + by);
});

function progress() {
	const s = sound.current;
	bars(wave, songWaves[sound.song], sound.position, 4);
	$("deck-now").textContent = clock(sound.position * s.seconds);
	wave.setAttribute("aria-valuenow", String(Math.round(sound.position * 100)));
}

function playing() {
	const s = sound.current;
	rows.forEach((li, i) => li.classList.toggle("playing", i === sound.song));
	songCover($("deck-art"), sound.song);
	songCover($("sc-art"), sound.song);
	$("deck-title").textContent = $("sc-title").textContent = s.title;
	$("deck-artist").textContent = $("sc-artist").textContent = s.artist;
	$("sc-state").textContent = sound.playing ? "Now playing" : "Last played";
	$("deck-long").textContent = clock(s.seconds);
	$("where-song").textContent = sound.playing ? `♪ ${s.title}` : "Sound off";
	for (const b of all("[data-toggle]")) {
		b.querySelector("use").setAttribute("href", sound.playing ? "#i-pause" : "#i-play");
		if ("words" in b.dataset) b.querySelector("span").textContent = sound.playing ? "Pause" : "Play something";
		else b.setAttribute("aria-label", sound.playing ? "Pause" : "Play");
	}
	root.classList.toggle("jam", sound.playing);
	if (!sound.playing) {
		feel("awake");
		spectrum.getContext("2d").clearRect(0, 0, spectrum.width, spectrum.height);
	} else if (!ticking) requestAnimationFrame(tick);
	progress();
}

let ticking = false;
let last = 0;
let level = 0;
const levels = new Uint8Array(1024);
function tick(now) {
	ticking = sound.playing;
	if (!ticking) return;
	requestAnimationFrame(tick);
	if (now - last < 40) return;
	last = now;
	sound.meter.getByteFrequencyData(levels);
	let low = 0;
	for (let i = 1; i < 60; i++) low += levels[i];
	low /= 59 * 255;
	level = level * 0.9 + low * 0.1;
	feel(low > level * 1.05 ? "sing" : "awake");
	progress();
	bands();
}

/* ---- Past 500 ---- */

const range = $("parts-range");
const PART = ["#ff5500", "#ff9a3d", "#5aa5f4", "#7a5fd0"];
songCover($("parts-art"), 4);
function parts() {
	const n = Number(range.value);
	$("parts-count").textContent = n.toLocaleString("en");
	range.style.setProperty("--fill-to", `${((n - 100) / 1900) * 100}%`);
	const more = Math.ceil(Math.max(0, n - 500) / 500);
	const names = [["hits", Math.min(500, n)]];
	for (let k = 1; k <= more; k++) names.push([`hits (${k} of ${more} - SC)`, Math.min(500, n - k * 500)]);
	$("parts-list").replaceChildren(...names.map(([name, count]) => make("li", {}, name, make("span", { textContent: String(count) }))));
	blocks(n);
}
function blocks(n) {
	// One block is five tracks; two rows are 500, where SoundCloud stops.
	const c = $("parts-blocks");
	const w = c.clientWidth;
	if (!w) return;
	const cell = w / 50;
	const gap = cell > 8 ? 3 : 2;
	const rowsOf = (r) => r * cell + Math.floor(r / 2) * 16;
	const h = rowsOf(8) - 8;
	c.style.height = `${h}px`;
	const dpr = Math.min(2, devicePixelRatio || 1);
	c.width = w * dpr;
	c.height = h * dpr;
	const ctx = c.getContext("2d");
	ctx.scale(dpr, dpr);
	const empty = css("--fill");
	for (let i = 0; i < 400; i++) {
		const r = Math.floor(i / 50);
		ctx.fillStyle = i * 5 < n ? PART[Math.floor(i / 100)] : empty;
		ctx.fillRect((i % 50) * cell, rowsOf(r), cell - gap, cell - gap);
	}
	const y = rowsOf(2) - 9;
	ctx.font = `11px ${css("--mono")}`;
	const text = "SoundCloud stops here";
	const long = ctx.measureText(text).width;
	ctx.fillStyle = css("--dim");
	ctx.textBaseline = "middle";
	ctx.fillText(text, w - long, y + 1);
	for (let x = 0; x < w - long - 10; x += 8) ctx.fillRect(x, y, 4, 2);
}
range.addEventListener("input", parts);

/* ---- Vanished ---- */

const goneList = $("gone-list");
const goneGo = $("gone-go");
const REASONS = { removed: "Removed", blocked: "Blocked" };
/** Which goes next: a downloaded one early, so it's seen to survive. */
const ORDER = [3, 1, 5, 4, 0, 2];
let there = [];
function fillGone() {
	there = SONGS.map((s, i) => {
		const li = make("li", {}, art(i), two(s.title, s.artist));
		if (s.saved) li.append(Object.assign(make("span", { className: "kept", title: "Downloaded" }, icon("saved"))));
		return { li, song: s, i };
	});
	goneList.replaceChildren(...there.map((t) => t.li));
	goneGo.textContent = "Take one down";
	$("gone-say").textContent = `${SONGS.length} tracks, all still there`;
}

/** Covers `li` with dithered squares of its background, calls `swap`, uncovers it. */
function dissolve(li, swap) {
	if (still.matches) return swap();
	const c = make("canvas", { className: "veil" });
	c.width = Math.ceil(li.clientWidth / 5);
	c.height = Math.ceil(li.clientHeight / 5);
	li.append(c);
	const ctx = c.getContext("2d");
	ctx.fillStyle = css("--panel");
	const start = performance.now();
	let swapped = false;
	const frame = (now) => {
		const k = (now - start) / 420;
		if (k >= 1 && !swapped) {
			swapped = true;
			swap();
			li.append(c);
		}
		const cut = k < 1 ? k * 1.05 : 2 - k;
		ctx.clearRect(0, 0, c.width, c.height);
		for (let y = 0; y < c.height; y++) for (let x = 0; x < c.width; x++) if (BAYER[((y & 7) << 3) | (x & 7)] < cut) ctx.fillRect(x, y, 1, 1);
		if (k < 2) requestAnimationFrame(frame);
		else c.remove();
	};
	requestAnimationFrame(frame);
}

goneGo.onclick = () => {
	if (!there.length) return fillGone();
	const i = ORDER[ORDER.length - there.length];
	const [t] = there.splice(there.findIndex((x) => x.i === i), 1);
	const why = i === 5 ? "blocked" : "removed";
	dissolve(t.li, () => {
		t.li.classList.add("lost");
		const parts = [art(t.i), two(t.song.title, t.song.artist)];
		if (t.song.saved) {
			const play = make("button", { type: "button", className: "pill" }, icon("play"), make("span", { className: "long", textContent: "Downloaded, play" }), make("span", { className: "short", textContent: "Play" }));
			play.onclick = () => sound.play(t.i);
			parts.push(play);
		}
		parts.push(make("div", { className: "fate" }, make("span", { className: "tag", textContent: REASONS[why] }), make("span", { className: "when", textContent: "Noticed just now" })));
		t.li.replaceChildren(...parts);
	});
	$("gone-say").textContent = `${t.song.title}: ${why === "removed" ? "taken down" : "blocked by the rights holder"}, and written down.${t.song.saved ? " You still have it." : ""}`;
	if (!there.length) goneGo.textContent = "Put them back";
};

/* ---- The equalizer ---- */

const PRESETS = {
	Flat: [[65, 0], [300, 0], [1600, 0], [8000, 0]],
	"Bass Boost": [[65, 9], [240, 2], [1600, 0], [8000, 0]],
	Warm: [[110, 4.5], [420, 2], [2600, -3], [9000, -5]],
	Bright: [[65, -2], [320, -2.5], [2600, 3], [9000, 8]],
	"Next door": [[70, 7], [260, 3], [1400, -13], [7000, -15]],
};
const DB = 16;
const RATE = 48000;
const spectrum = $("spectrum");
const toX = (f) => Math.log(f / 20) / Math.log(1000);
const toF = (x) => 20 * 1000 ** x;
let eq = [];

/** The gain in dB at `f` of a peaking band (the Audio EQ Cookbook's, as Web Audio's). */
function gainAt({ f: f0, gain, q }, f) {
	const A = 10 ** (gain / 40);
	const w0 = (2 * Math.PI * f0) / RATE;
	const alpha = Math.sin(w0) / (2 * q);
	const w = (2 * Math.PI * f) / RATE;
	const c = Math.cos(w0);
	const part = (a0, a1, a2) => (a0 + a1 * Math.cos(w) + a2 * Math.cos(2 * w)) ** 2 + (a1 * Math.sin(w) + a2 * Math.sin(2 * w)) ** 2;
	return 10 * Math.log10(part(1 + alpha * A, -2 * c, 1 - alpha * A) / part(1 + alpha / A, -2 * c, 1 - alpha / A));
}

const points = ["Low", "Low mid", "High mid", "High"].map((name, i) => {
	const label = make("span");
	const b = make("button", { type: "button" }, label);
	b.setAttribute("role", "slider");
	b.setAttribute("aria-label", `${name} band`);
	b.setAttribute("aria-valuemin", String(-DB));
	b.setAttribute("aria-valuemax", String(DB));
	b.addEventListener("pointerdown", (e) => b.setPointerCapture(e.pointerId));
	b.addEventListener("pointermove", (e) => {
		if (!b.hasPointerCapture(e.pointerId)) return;
		const r = $("graph").getBoundingClientRect();
		shape(i, toF(clamp((e.clientX - r.left) / r.width, 0.02, 0.98)), (0.5 - (e.clientY - r.top) / r.height) * 2 * DB);
	});
	b.addEventListener("keydown", (e) => {
		const { f, gain } = eq[i];
		const to = { ArrowUp: [f, gain + 1], ArrowDown: [f, gain - 1], ArrowRight: [f * 1.12, gain], ArrowLeft: [f / 1.12, gain] }[e.key];
		if (!to) return;
		e.preventDefault();
		shape(i, ...to);
	});
	$("points").append(b);
	return { b, label };
});

function shape(i, f, gain) {
	eq[i] = { ...eq[i], f: clamp(f, 24, 18000), gain: clamp(gain, 1 - DB, DB - 1) };
	drawEq();
}

function preset(name) {
	eq = PRESETS[name].map(([f, gain]) => ({ f, gain, q: 0.9 }));
	drawEq(name);
}

function drawEq(name) {
	for (const b of $("presets").children) {
		b.classList.toggle("on", b.textContent === name);
		b.setAttribute("aria-pressed", String(b.textContent === name));
	}
	const y = (db) => 160 - (clamp(db, -DB, DB) / DB) * 160;
	const line = Array.from({ length: 161 }, (_, i) => {
		const f = toF(i / 160);
		return `${(i / 160) * 1000} ${y(eq.reduce((sum, b) => sum + gainAt(b, f), 0)).toFixed(1)}`;
	}).join("L");
	const grid = [50, 100, 200, 500, 1000, 2000, 5000, 10000].map((f) => `<line x1="${toX(f) * 1000}" x2="${toX(f) * 1000}" y1="0" y2="320"/>`).join("") + [-12, -6, 6, 12].map((d) => `<line x1="0" x2="1000" y1="${y(d)}" y2="${y(d)}"/>`).join("");
	$("curve").innerHTML = `${grid}<line class="zero" x1="0" x2="1000" y1="160" y2="160"/><path class="shape" d="M0 160L${line}L1000 160Z"/><path class="edge" d="M${line}"/>`;
	eq.forEach((b, i) => {
		const p = points[i];
		const hz = b.f < 1000 ? `${Math.round(b.f)} Hz` : `${(b.f / 1000).toFixed(1)} kHz`;
		const db = `${b.gain >= 0 ? "+" : ""}${b.gain.toFixed(1)} dB`;
		p.b.style.left = `${toX(b.f) * 100}%`;
		p.b.style.top = `${y(b.gain) / 3.2}%`;
		p.b.classList.toggle("low", b.gain > 8);
		p.label.textContent = `${hz} ${db}`;
		p.b.setAttribute("aria-valuenow", b.gain.toFixed(1));
		p.b.setAttribute("aria-valuetext", `${hz}, ${db}`);
	});
	sound.equalize(eq);
}

/** What is sounding, behind the curve, in blocks. */
function bands() {
	const r = spectrum.getBoundingClientRect();
	if (r.bottom < 0 || r.top > innerHeight) return;
	const [w, h] = [Math.round(r.width / 6), Math.round(r.height / 6)];
	if (spectrum.width !== w) spectrum.width = w;
	if (spectrum.height !== h) spectrum.height = h;
	const ctx = spectrum.getContext("2d");
	ctx.clearRect(0, 0, w, h);
	ctx.fillStyle = css("--orange");
	const per = sound.ctx.sampleRate / sound.meter.fftSize;
	for (let x = 0; x < w; x += 2) {
		const bin = clamp(Math.round(toF((x + 0.5) / w) / per), 1, 1023);
		const tall = (levels[bin] / 255) ** 1.6 * h * 0.9;
		for (let y = 0; y < tall; y++) if (1 - (y / h) * 1.1 > BAYER[((y & 7) << 3) | (x & 7)]) ctx.fillRect(x, h - 1 - y, 1, 1);
	}
}
for (const name of Object.keys(PRESETS)) $("presets").append(make("button", { type: "button", className: "pill", textContent: name, onclick: () => preset(name) }));

/* ---- Offline ---- */

const saved = SONGS.map((s) => (s.title === "Window Seat" ? 1 : 0));
const saveRows = SONGS.map((s, i) => {
	const state = make("span", { className: "state" });
	const li = make("li", {}, art(i), two(s.title, s.artist), state);
	$("save-list").append(li);
	return { li, state };
});
function file(i, fresh) {
	const s = SONGS[i];
	const name = `${String(i + 1).padStart(4, "0")} ${s.artist} - ${s.title}.m4a`;
	const li = make("li", { title: name, className: fresh ? "new" : "" }, icon("file"), make("span", { textContent: name }));
	li.dataset.i = i;
	const after = [...$("files").children].find((o) => Number(o.dataset.i) > i);
	$("files").insertBefore(li, after ?? null);
}
function drawSaved() {
	const wifi = $("wifi").checked;
	saveRows.forEach(({ li, state }, i) => {
		const done = saved[i] >= 1;
		li.classList.toggle("off", !done && !wifi);
		state.classList.toggle("ring", saved[i] > 0 && !done);
		state.style.setProperty("--done", `${saved[i] * 100}%`);
		if (done && !state.firstChild) state.append(icon("saved"));
		if (!done) state.replaceChildren();
	});
	const left = saved.filter((v) => v < 1).length;
	const b = $("save-all");
	b.disabled = saving || (!wifi && left > 0);
	b.querySelector("span").textContent = saving ? "Downloading…" : left ? "Download all" : "Start over";
}
let saving = false;
$("save-all").onclick = () => {
	if (saved.every((v) => v >= 1)) {
		saved.fill(0);
		$("files").replaceChildren();
		return drawSaved();
	}
	saving = true;
	const speed = SONGS.map((_, i) => 0.012 + 0.01 * ((i * 0.61) % 1));
	const step = () => {
		// Two at a time, like the app; the Wi-Fi switch pauses them.
		if ($("wifi").checked) {
			let busy = 0;
			for (let i = 0; i < saved.length && busy < 2; i++) {
				if (saved[i] >= 1) continue;
				busy++;
				saved[i] = Math.min(1, saved[i] + speed[i] * 1.6);
				if (saved[i] === 1) file(i, true);
			}
		}
		saving = saved.some((v) => v < 1);
		drawSaved();
		if (saving) setTimeout(step, 33);
	};
	step();
};
$("wifi").onchange = drawSaved;
saved.forEach((v, i) => v && file(i));

/* ---- Links ---- */

cover(all("[data-face]")[0], ["#7a5fd0", "#ff9a86", "#ffe3b8"], 21);

/** The soundcloud.com path of an address, or why there is none. */
function pathOf(text) {
	const raw = text.trim();
	if (!raw) return { why: "Paste a soundcloud.com link first." };
	let url;
	try {
		url = new URL(/^https?:\/\//i.test(raw) ? raw : `https://${raw}`);
	} catch {
		return { why: "That doesn't look like a link." };
	}
	if (url.hostname === "on.soundcloud.com") return { why: "That's a short link. Open it, then copy the full address." };
	if (!/^(www\.|m\.)?soundcloud\.com$/.test(url.hostname) && url.hostname !== "listen.sc") return { why: "That isn't a soundcloud.com link." };
	const path = url.pathname.replace(/^\/+|\/+$/g, "");
	return path ? { path } : { why: "That's the front page. Pick a track, a playlist or a profile." };
}

async function preview(path) {
	const link = `https://listen.sc/${path}`;
	const r = await fetch(`/oembed?url=${encodeURIComponent(link)}`);
	const d = r.ok ? await r.json() : null;
	$("embed-link").textContent = $("embed-link").href = link;
	$("embed-by").textContent = d?.author_name ?? "";
	$("embed-title").textContent = d?.title ?? "Open in SwiftCloud";
	const img = $("embed-art");
	img.hidden = !d?.thumbnail_url;
	if (d?.thumbnail_url) img.src = d.thumbnail_url;
	return Boolean(d);
}

$("swap").onsubmit = async (e) => {
	e.preventDefault();
	const { path, why } = pathOf($("swap-in").value);
	const tell = $("swap-say");
	if (why) return void (tell.textContent = why);
	const link = `https://listen.sc/${path}`;
	let copied = false;
	try {
		await navigator.clipboard.writeText(link);
		copied = true;
	} catch {}
	$("swap-in").value = link;
	tell.textContent = copied ? "Copied. Paste it anywhere." : "There you go, copy it from the box.";
	const known = await preview(path).catch(() => true);
	if (!known) tell.textContent += " SoundCloud doesn't know this one, though, so check the address.";
};
new IntersectionObserver((seen, o) => {
	if (!seen.some((s) => s.isIntersecting)) return;
	o.disconnect();
	preview("forss/flickermood").catch(() => {});
}, { rootMargin: "600px" }).observe($("links"));

/* ---- Downloads: this computer's first ---- */

(() => {
	const ua = navigator.userAgent;
	const os = /iphone|ipad|android/i.test(ua) || (/mac/i.test(ua) && navigator.maxTouchPoints > 1) ? null : /mac/i.test(ua) ? "mac" : /win/i.test(ua) ? "windows" : /linux|x11/i.test(ua) ? "linux" : null;
	const main = document.querySelector("[data-download]");
	if (os) {
		main.href = `/_/download/${os}`;
		main.querySelector("span").textContent = `Download for ${{ mac: "Mac", windows: "Windows", linux: "Linux" }[os]}`;
	} else {
		// A phone: it's for later.
		main.href = "#get";
		main.querySelector("span").textContent = "See the downloads";
		document.querySelector("[data-others]").remove();
	}
})();

/* ---- Go ---- */

/** Whatever draws with the theme's colours. */
function repaint() {
	bars($("wave"), pageWave, clamp(scrollY / pageMax(), 0, 1));
	progress();
	parts();
}

fillGone();
preset("Bass Boost");
drawSaved();
parts();
sound.addEventListener("change", playing);
playing();
measure();
addEventListener("scroll", follow, { passive: true });
new ResizeObserver(() => {
	measure();
	repaint();
}).observe(document.body);
document.fonts.ready.then(() => {
	measure();
	repaint();
});
