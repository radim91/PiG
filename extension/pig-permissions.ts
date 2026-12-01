/**
 * PiG permission gate.
 *
 * Pi has no built-in tool-approval system: it does not ask before running a
 * tool unless an extension's `tool_call` hook requests confirmation. This
 * extension is therefore PiG's actual enforcement point. PiG's GTK side only
 * renders dialogs and edits policy; it never enforces anything itself, and a
 * decision made here holds even if the GTK process is busy.
 *
 * Loaded into every child PiG spawns with `pi --mode rpc -e <this file>`,
 * rather than relying on `~/.pi/agent/extensions/` auto-discovery, so the gate
 * is present regardless of the user's own extension configuration.
 *
 * Contract with PiG (kept in sync with `crates/pi-client/src/project/`):
 *
 * - `PIG_POLICY_FILE` names a JSON policy document written by PiG
 *   (`policy.rs`'s `PolicyDocument`). Re-read on each call so a policy edit
 *   takes effect without restarting the child.
 * - Dialogs are raised as `ctx.ui.select` whose title is
 *   `pig-permission:<json>` (`permission_request.rs`). The marker lets PiG tell
 *   its own dialogs apart from any other extension's `select`.
 * - The option strings are exactly those in `permission_request.rs`'s `choice`.
 */

import { readFileSync } from "node:fs";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

/** Must match `permission_request.rs`'s `PERMISSION_MARKER`. */
const PERMISSION_MARKER = "pig-permission:";

/** Must match `permission_request.rs`'s `choice` module. */
const CHOICE = {
	allowOnce: "Allow once",
	allowSession: "Allow for session",
	allowProject: "Allow for project",
	deny: "Deny",
} as const;

const CHOICES = [CHOICE.allowOnce, CHOICE.allowSession, CHOICE.allowProject, CHOICE.deny];

type Verdict = "allow" | "deny";
type DefaultPolicy = "ask" | "allow_project" | "deny";

interface Rule {
	tool?: string;
	pattern?: string;
	verdict: Verdict;
}

interface PolicyDocument {
	version: number;
	default: DefaultPolicy;
	rules?: Rule[];
	readOnlyTools?: string[];
}

/** Fallback when no policy file is configured or it cannot be read. */
const FALLBACK_POLICY: PolicyDocument = {
	version: 1,
	default: "ask",
	rules: [],
	readOnlyTools: ["read", "grep", "find", "ls", "list_peers"],
};

/**
 * Which input field a pattern matches against, per tool.
 * Mirrors `policy.rs`'s `subject_for`.
 */
function subjectFor(toolName: string, input: Record<string, unknown>): string | undefined {
	const str = (v: unknown) => (typeof v === "string" ? v : undefined);
	switch (toolName) {
		case "bash":
		case "powershell":
			return str(input.command);
		case "read":
		case "write":
		case "edit":
			return str(input.path);
		default:
			for (const key of ["command", "path", "file", "url", "pattern"]) {
				const v = str(input[key]);
				if (v !== undefined) return v;
			}
			return undefined;
	}
}

/**
 * Glob matching. Mirrors `policy.rs`'s `glob_match`, including `\` escaping,
 * so a rule PiG stores behaves identically on both sides.
 */
function globMatch(pattern: string, subject: string): boolean {
	const p = [...pattern];
	const s = [...subject];
	let pi = 0;
	let si = 0;
	let starP = -1;
	let starS = 0;

	while (si < s.length) {
		if (pi + 1 < p.length && p[pi] === "\\" && p[pi + 1] === s[si]) {
			pi += 2;
			si += 1;
		} else if (pi < p.length && p[pi] !== "\\" && (p[pi] === "?" || p[pi] === s[si])) {
			pi += 1;
			si += 1;
		} else if (pi < p.length && p[pi] === "*") {
			while (pi < p.length && p[pi] === "*") pi += 1;
			starP = pi;
			starS = si;
		} else if (starP >= 0) {
			starS += 1;
			pi = starP;
			si = starS;
		} else {
			return false;
		}
	}
	while (pi < p.length && p[pi] === "*") pi += 1;
	return pi === p.length;
}

function ruleMatches(rule: Rule, toolName: string, input: Record<string, unknown>): boolean {
	if (rule.tool !== undefined && rule.tool !== toolName) return false;
	if (rule.pattern === undefined) return true;
	const subject = subjectFor(toolName, input);
	// A pattern with nothing to match against cannot match.
	if (subject === undefined) return false;
	return globMatch(rule.pattern, subject);
}

export default function (pi: ExtensionAPI) {
	const policyFile = process.env.PIG_POLICY_FILE;

	// Decisions held only for the lifetime of this process; never persisted.
	// Keyed by tool name plus the exact subject the user saw, so "allow for
	// session" does not silently widen to other calls of the same tool.
	const sessionAllows = new Set<string>();
	const sessionDenies = new Set<string>();
	const sessionKey = (toolName: string, input: Record<string, unknown>) =>
		`${toolName}\u0000${subjectFor(toolName, input) ?? ""}`;

	let warnedAboutPolicy = false;

	/** Read the policy fresh, so edits apply without restarting the child. */
	function loadPolicy(): PolicyDocument {
		if (!policyFile) return FALLBACK_POLICY;
		try {
			const parsed = JSON.parse(readFileSync(policyFile, "utf8")) as PolicyDocument;
			if (typeof parsed?.default !== "string") throw new Error("missing `default`");
			return parsed;
		} catch (error) {
			// A missing file is normal before PiG has written one. Anything else
			// is reported once, then we fail safe to "ask".
			const code = (error as NodeJS.ErrnoException)?.code;
			if (code !== "ENOENT" && !warnedAboutPolicy) {
				warnedAboutPolicy = true;
				console.error(`[pig] cannot read policy ${policyFile}: ${String(error)}`);
			}
			return FALLBACK_POLICY;
		}
	}

	pi.on("tool_call", async (event, ctx) => {
		const toolName = event.toolName;
		const input = (event.input ?? {}) as Record<string, unknown>;
		const policy = loadPolicy();

		// 1. Rules win, in list order, first match.
		for (const rule of policy.rules ?? []) {
			if (ruleMatches(rule, toolName, input)) {
				return rule.verdict === "allow"
					? undefined
					: { block: true, reason: "Blocked by PiG permission policy" };
			}
		}

		// 2. In-memory decisions from earlier dialogs this session.
		const key = sessionKey(toolName, input);
		if (sessionAllows.has(key)) return undefined;
		if (sessionDenies.has(key)) {
			return { block: true, reason: "Denied earlier in this session" };
		}

		// 3. Project default.
		if (policy.default === "allow_project") return undefined;
		if (policy.default === "deny") {
			return { block: true, reason: "Blocked by PiG permission policy" };
		}

		// 4. Default is "ask", but read-only tools are not worth asking about.
		//
		// Measured against pi 1.6.1, no built-in tool declares annotations, so
		// the MCP-hint heuristic alone would classify `read` and `ls` as
		// needing approval. PiG therefore sends an explicit read-only list, and
		// annotations are consulted only for tools that actually declare them.
		const readOnly = policy.readOnlyTools ?? FALLBACK_POLICY.readOnlyTools ?? [];
		const hints = pi.getAllTools().find((t) => t.name === toolName)?.annotations;
		if (hints?.readOnlyHint === true) return undefined;
		if (hints?.destructiveHint !== true && readOnly.includes(toolName)) return undefined;

		// 5. Ask the user.
		if (!ctx.hasUI) {
			// No way to ask: refuse rather than silently allow.
			return { block: true, reason: "No UI available to approve this tool call" };
		}

		const request = JSON.stringify({
			toolName,
			input,
			subject: subjectFor(toolName, input),
		});

		let choice: string | undefined;
		try {
			choice = await ctx.ui.select(`${PERMISSION_MARKER}${request}`, CHOICES);
		} catch (error) {
			console.error(`[pig] permission dialog failed: ${String(error)}`);
			return { block: true, reason: "Permission dialog failed" };
		}

		switch (choice) {
			case CHOICE.allowOnce:
				return undefined;
			case CHOICE.allowSession:
				sessionAllows.add(key);
				return undefined;
			case CHOICE.allowProject:
				// PiG persists this to projects.toml and rewrites the policy
				// file; holding it in memory too keeps this call and any
				// immediately following ones from asking again before that
				// write lands.
				sessionAllows.add(key);
				return undefined;
			default:
				// Deny, an unknown answer, or a dismissed dialog. Refusing to
				// answer is never consent.
				if (choice === CHOICE.deny) sessionDenies.add(key);
				return { block: true, reason: "Denied by user" };
		}
	});
}
