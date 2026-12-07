// The model catalog's upstream sources, recorded once and replayed at every
// image build.
//
// `npm run generate-models` in upstream's packages/ai fetches these eight
// listings (models.dev twice, OpenRouter three times, the Vercel AI Gateway,
// NVIDIA NIM, Radius) and compiles the built-in catalog from them. The
// model-catalog.json fixture is read off that catalog, so without a recording
// the fixture is a snapshot of whenever the image was built and moves with
// pricing and listings every day, whatever upstream committed.
//
// The recording lives in tests/fixtures/ts-parity/model-catalog-sources/ with
// snapshot.json, which names each source's URL, file and SHA-256, and the
// time it was recorded. Re-record with `make model-catalog-snapshot`.
//
// As a Node preload (NODE_OPTIONS=--import=<this file>) it replaces fetch
// for the generate step: a recorded URL is answered with its recorded body,
// and any other URL throws. A source upstream adds therefore fails the image
// build, where it is seen, instead of reaching the network and drifting.
//
// Usage:
//   node model-catalog-sources.mjs check <snapshot-dir>   verify a recording
//   node model-catalog-sources.mjs record <snapshot-dir>  make a recording
//   (as a preload: --import=<this file>, MODEL_CATALOG_SOURCES=<snapshot-dir>)

/** Each listing generate-models fetches, keyed by the exact URL it requests. */
export const SOURCES = [
	{ name: "models-dev", url: "https://models.dev/experimental/v2.0/api.json" },
	{ name: "models-dev-decisions", url: "https://models.dev/models.json?type=decision" },
	{ name: "openrouter", url: "https://openrouter.ai/api/v1/models" },
	{ name: "openrouter-image", url: "https://openrouter.ai/api/v1/models?output_modalities=image" },
	{ name: "openrouter-decisions", url: "https://openrouter.ai/api/v1/models?output_modalities=decisions" },
	{ name: "vercel-ai-gateway", url: "https://ai-gateway.vercel.sh/v1/models" },
	{ name: "nvidia-nim", url: "https://integrate.api.nvidia.com/v1/models" },
	{ name: "radius", url: "https://radius.pi.dev/v1/config" },
];

const byUrl = new Map(SOURCES.map((source) => [source.url, source]));

async function readSnapshot(dir) {
	const { readFile } = await import("node:fs/promises");
	const { join } = await import("node:path");
	return JSON.parse(await readFile(join(dir, "snapshot.json"), "utf8"));
}

async function check(dir) {
	const { readFile } = await import("node:fs/promises");
	const { createHash } = await import("node:crypto");
	const { join } = await import("node:path");
	const snapshot = await readSnapshot(dir);
	const problems = [];
	const recorded = new Set();
	for (const entry of snapshot.sources) {
		recorded.add(entry.url);
		const source = byUrl.get(entry.url);
		if (!source) {
			problems.push(`snapshot has ${entry.url}, which generate-models no longer fetches`);
			continue;
		}
		if (entry.file !== `${source.name}.json`) problems.push(`${entry.url} is kept as ${entry.file}`);
		const body = await readFile(join(dir, entry.file)).catch(() => undefined);
		if (body === undefined) {
			problems.push(`${entry.file} is missing`);
			continue;
		}
		const digest = createHash("sha256").update(body).digest("hex");
		if (digest !== entry.sha256) problems.push(`${entry.file} does not match its recorded SHA-256`);
		let parsed;
		try {
			parsed = JSON.parse(body.toString("utf8"));
		} catch {
			problems.push(`${entry.file} is not JSON`);
			continue;
		}
		if (parsed === null || typeof parsed !== "object") problems.push(`${entry.file} is not a JSON object`);
	}
	for (const source of SOURCES) {
		if (!recorded.has(source.url)) problems.push(`generate-models fetches ${source.url}, which the snapshot lacks`);
	}
	return problems;
}

async function record(dir) {
	const { mkdir, writeFile } = await import("node:fs/promises");
	const { createHash } = await import("node:crypto");
	const { join } = await import("node:path");
	await mkdir(dir, { recursive: true });
	const real = globalThis.fetch;
	const sources = [];
	for (const source of SOURCES) {
		process.stderr.write(`fetching ${source.url}\n`);
		const response = await real(source.url, { headers: { accept: "application/json" } });
		if (!response.ok) throw new Error(`${source.url} returned ${response.status}`);
		const body = Buffer.from(await response.arrayBuffer());
		JSON.parse(body.toString("utf8")); // an error page must not become the catalog
		const file = `${source.name}.json`;
		await writeFile(join(dir, file), body);
		sources.push({ name: source.name, url: source.url, file, sha256: createHash("sha256").update(body).digest("hex") });
	}
	const snapshot = { recordedAt: new Date().toISOString(), sources };
	await writeFile(join(dir, "snapshot.json"), `${JSON.stringify(snapshot, null, "\t")}\n`);
	process.stderr.write(`recorded ${sources.length} sources at ${snapshot.recordedAt}\n`);
}

async function replay() {
	const { readFile } = await import("node:fs/promises");
	const { join } = await import("node:path");
	const dir = process.env.MODEL_CATALOG_SOURCES;
	if (!dir) throw new Error("MODEL_CATALOG_SOURCES names the recorded sources directory");
	const snapshot = await readSnapshot(dir);
	const bodies = new Map();
	for (const entry of snapshot.sources) {
		bodies.set(entry.url, await readFile(join(dir, entry.file)));
	}
	globalThis.fetch = async function (input) {
		const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
		const body = bodies.get(url);
		if (body === undefined) {
			throw new Error(`model-catalog-sources: ${url} is not a recorded source; record it with make model-catalog-snapshot`);
		}
		return new Response(body, { status: 200, headers: { "content-type": "application/json" } });
	};
}

const [command, dir] = process.argv.slice(2);
if (command === "check" && dir) {
	const problems = await check(dir);
	for (const problem of problems) console.error(problem);
	process.exit(problems.length === 0 ? 0 : 1);
} else if (command === "record" && dir) {
	await record(dir);
} else if (process.env.MODEL_CATALOG_SOURCES) {
	// No command: running as the preload.
	await replay();
} else if (command !== undefined) {
	throw new Error("usage: model-catalog-sources.mjs (check|record) <snapshot-dir>");
}
