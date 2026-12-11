// listen.sc, deployed with the Cloudflare CLI: `cf deploy` here (after `cf auth login`).
// The domain must be a zone on the Cloudflare account (registered at Porkbun, its
// nameservers pointed at Cloudflare). `npm test` checks the Worker; LIVE=1 also asks SoundCloud.
export default {
	worker: {
		name: "listen-sc",
		entrypoint: "./src/index.js",
		compatibilityDate: "2026-12-01",
		domains: ["listen.sc"],
	},
};
