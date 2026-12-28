// The songs on the page, made up as they play: a small sequencer over Web Audio, through the
// equalizer the page shows. Nothing sounds until someone presses play.

const NOTES = { C: 0, "C#": 1, D: 2, Eb: 3, E: 4, F: 5, "F#": 6, G: 7, Ab: 8, A: 9, Bb: 10, B: 11 };
const CHORDS = { maj7: [0, 4, 7, 11, 14], m7: [0, 3, 7, 10, 14], sus: [0, 5, 7, 12, 14], maj: [0, 4, 7, 12, 16], m: [0, 3, 7, 12, 15] };

export const SONGS = [
	{ title: "Cumulus", artist: "Nimbus Kid", bpm: 82, swing: 0.16, bars: 24, art: ["#ff7a3d", "#ffc27a", "#fff0cf"], chords: "F.maj7 E.m7 D.m7 C.maj7", drums: "lofi", lead: "2-4-1-3-0-2-4-", tone: "keys" },
	{ title: "Window Seat", artist: "Altostratus", bpm: 100, swing: 0, bars: 28, art: ["#3b6fe0", "#8fb9ff", "#ffe3b8"], chords: "A.m7 F.maj7 C.maj7 G.sus", drums: "soft", lead: "0-1-2-3-4-3-2-1-", tone: "pluck", saved: true },
	{ title: "Soft Landing", artist: "The Drizzles", bpm: 70, swing: 0, bars: 16, art: ["#7a4bb5", "#d886c4", "#ffd9e6"], chords: "D.maj7 B.m7 G.maj7 A.sus", drums: "none", lead: "4---2---3---1---", tone: "bell", saved: true },
	{ title: "Low Pressure", artist: "Nimbus Kid", bpm: 122, swing: 0.05, bars: 32, art: ["#0f7a6c", "#57d0a5", "#e9ffd6"], chords: "C.m7 Ab.maj7 F.m7 G.m7", drums: "house", lead: "--2--3--4--3-1--", tone: "pluck" },
	{ title: "Paper Plane", artist: "Soft Front", bpm: 112, swing: 0, bars: 28, art: ["#d23a5e", "#ff9a86", "#fff1c9"], chords: "G.maj E.m C.maj D.sus", drums: "soft", lead: "4-3-2-4-3-1-2-0-", tone: "chip", saved: true },
	{ title: "Overcast, but Cosy", artist: "Altostratus", bpm: 76, swing: 0.18, bars: 20, art: ["#46506e", "#97a4c4", "#eef1f7"], chords: "Bb.maj7 G.m7 Eb.maj7 F.sus", drums: "lofi", lead: "3--2--4-1--0--2-", tone: "keys" },
].map((s) => ({
	...s,
	chords: s.chords.split(" ").map((c) => {
		const [root, kind] = c.split(".");
		return { root: NOTES[root], notes: CHORDS[kind] };
	}),
	steps: s.bars * 16,
	seconds: (s.bars * 4 * 60) / s.bpm,
}));

const DRUMS = {
	//      kick                snare               hat
	lofi: ["x------x--x-----", "----x-------x---", "x-x-x-x-x-x-x-xx"],
	soft: ["x-------x-x-----", "----x-------x---", "--x---x---x---x-"],
	house: ["x---x---x---x---", "----x-------x---", "--x---x---x---x-"],
	none: ["", "", ""],
};

const hz = (n) => 440 * 2 ** ((n - 69) / 12);

export class Sound extends EventTarget {
	constructor() {
		super();
		this.song = 0;
		this.step = 0;
		this.playing = false;
		this.bands = [];
	}

	changed() {
		this.dispatchEvent(new Event("change"));
	}

	get current() {
		return SONGS[this.song];
	}

	/** How far the song is, 0…1. */
	get position() {
		return Math.min(1, this.step / this.current.steps);
	}

	#open() {
		if (this.ctx) return;
		const ctx = (this.ctx = new (window.AudioContext || window.webkitAudioContext)());
		this.input = ctx.createGain();
		let node = this.input;
		this.filters = Array.from({ length: 4 }, () => {
			const f = ctx.createBiquadFilter();
			f.type = "peaking";
			node.connect(f);
			node = f;
			return f;
		});
		const limiter = ctx.createDynamicsCompressor();
		limiter.threshold.value = -9;
		limiter.ratio.value = 16;
		limiter.attack.value = 0.002;
		this.out = ctx.createGain();
		this.out.gain.value = 0.55;
		this.meter = ctx.createAnalyser();
		this.meter.fftSize = 2048;
		this.meter.smoothingTimeConstant = 0.78;
		node.connect(limiter).connect(this.meter).connect(this.out).connect(ctx.destination);
		this.noise = ctx.createBuffer(1, ctx.sampleRate / 2, ctx.sampleRate);
		const d = this.noise.getChannelData(0);
		for (let i = 0; i < d.length; i++) d[i] = Math.random() * 2 - 1;
		this.#tune();
	}

	/** [{ f, gain, q }]: the equalizer, heard at once. */
	equalize(bands) {
		this.bands = bands;
		this.#tune();
	}

	#tune() {
		this.filters?.forEach((f, i) => {
			const b = this.bands[i] ?? { f: 1000, gain: 0, q: 1 };
			const now = this.ctx.currentTime;
			f.frequency.setTargetAtTime(b.f, now, 0.02);
			f.gain.setTargetAtTime(b.gain, now, 0.02);
			f.Q.setTargetAtTime(b.q, now, 0.02);
		});
	}

	play(song = this.song) {
		this.#open();
		this.ctx.resume();
		if (song !== this.song || this.step >= SONGS[song].steps) this.step = 0;
		this.song = song;
		this.#hush();
		this.playing = true;
		this.next = this.ctx.currentTime + 0.06;
		clearInterval(this.timer);
		this.timer = setInterval(() => this.#ahead(), 30);
		this.#ahead();
		this.changed();
	}

	pause() {
		this.playing = false;
		clearInterval(this.timer);
		this.#hush();
		this.changed();
	}

	toggle() {
		this.playing ? this.pause() : this.play();
	}

	skip(by) {
		const song = (this.song + by + SONGS.length) % SONGS.length;
		this.step = 0;
		if (this.playing) this.play(song);
		else {
			this.song = song;
			this.changed();
		}
	}

	seek(to) {
		this.step = Math.floor(Math.min(0.995, Math.max(0, to)) * this.current.steps);
		if (this.playing) this.play();
		else this.changed();
	}

	/** Lets go of whatever still rings, without a click. */
	#hush() {
		if (this.bus) {
			const old = this.bus;
			old.gain.setTargetAtTime(0, this.ctx.currentTime, 0.02);
			setTimeout(() => old.disconnect(), 250);
		}
		this.bus = this.ctx.createGain();
		this.bus.connect(this.input);
	}

	#ahead() {
		// A hidden tab's timers run once a second.
		const until = this.ctx.currentTime + (document.hidden ? 1.4 : 0.12);
		while (this.playing && this.next < until) {
			const s = this.current;
			if (this.step >= s.steps) {
				this.step = 0;
				this.song = (this.song + 1) % SONGS.length;
				this.changed();
				continue;
			}
			const sixteenth = 60 / s.bpm / 4;
			this.#beat(s, this.step, this.next + (this.step % 2 ? sixteenth * s.swing : 0), sixteenth);
			this.next += sixteenth;
			this.step++;
		}
	}

	#beat(s, step, at, sixteenth) {
		const bar = Math.floor(step / 16);
		const i = step % 16;
		const chord = s.chords[bar % s.chords.length];
		const full = bar >= 2 && bar < s.bars - 1;
		if (i === 0) {
			for (const n of chord.notes.slice(0, 4)) this.#pad(48 + chord.root + n, at, sixteenth * 16);
		}
		if (bar >= 1 && (i === 0 || (full && (i === 7 || i === 10)))) this.#bass(36 + ((chord.root + 5) % 12) - 5, at, sixteenth * (i ? 2.5 : 5));
		const note = s.lead[i % s.lead.length];
		// A bar in four rests, so it breathes.
		if (note !== "-" && note !== undefined && bar % 4 !== 3) {
			const n = chord.notes[Number(note)];
			this.#lead(s.tone, 60 + chord.root + n + (bar % 8 > 5 ? 12 : 0), at, sixteenth);
		}
		if (!full) return;
		const [kick, snare, hat] = DRUMS[s.drums];
		if (kick[i] === "x") this.#kick(at);
		if (snare[i] === "x") this.#hiss(at, 0.16, 1900, "bandpass", 0.32);
		if (hat[i] === "x") this.#hiss(at, 0.04, 8200, "highpass", i % 4 ? 0.07 : 0.11);
	}

	#voice(type, freq, at, peak, attack, hold, release, cutoff) {
		const { ctx } = this;
		const o = ctx.createOscillator();
		o.type = type;
		o.frequency.value = freq;
		const g = ctx.createGain();
		g.gain.setValueAtTime(0, at);
		g.gain.linearRampToValueAtTime(peak, at + attack);
		g.gain.setTargetAtTime(0.0001, at + attack + hold, release);
		let node = o;
		if (cutoff) {
			const f = ctx.createBiquadFilter();
			f.type = "lowpass";
			f.frequency.value = cutoff;
			node = o.connect(f);
		}
		node.connect(g).connect(this.bus);
		o.start(at);
		o.stop(at + attack + hold + release * 6);
		return o;
	}

	#pad(note, at, long) {
		this.#voice("sawtooth", hz(note) * 1.003, at, 0.035, 0.25, long - 0.4, 0.22, 850);
		this.#voice("triangle", hz(note) * 0.997, at, 0.06, 0.2, long - 0.4, 0.22);
	}

	#bass(note, at, long) {
		this.#voice("triangle", hz(note), at, 0.3, 0.012, long * 0.6, 0.09, 420);
	}

	#lead(tone, note, at, sixteenth) {
		const f = hz(note);
		if (tone === "chip") this.#voice("square", f, at, 0.045, 0.004, sixteenth, 0.09, 3200);
		else if (tone === "bell") {
			this.#voice("sine", f, at, 0.13, 0.005, 0.02, 0.7);
			this.#voice("sine", f * 3.01, at, 0.025, 0.003, 0.01, 0.25);
		} else if (tone === "pluck") {
			this.#voice("triangle", f, at, 0.13, 0.004, 0.02, 0.16);
			this.#voice("sawtooth", f, at, 0.025, 0.004, 0.01, 0.06, 2600);
		} else {
			this.#voice("sine", f, at, 0.14, 0.008, 0.05, 0.28);
			this.#voice("triangle", f * 2, at, 0.022, 0.004, 0.01, 0.12);
		}
	}

	#kick(at) {
		const o = this.#voice("sine", 130, at, 0.7, 0.003, 0.05, 0.07);
		o.frequency.setValueAtTime(130, at);
		o.frequency.exponentialRampToValueAtTime(44, at + 0.09);
	}

	#hiss(at, long, freq, type, peak) {
		const { ctx } = this;
		const n = ctx.createBufferSource();
		n.buffer = this.noise;
		const f = ctx.createBiquadFilter();
		f.type = type;
		f.frequency.value = freq;
		const g = ctx.createGain();
		g.gain.setValueAtTime(peak, at);
		g.gain.exponentialRampToValueAtTime(0.0008, at + long);
		n.connect(f).connect(g).connect(this.bus);
		n.start(at, Math.random() * 0.2, long + 0.05);
	}
}
