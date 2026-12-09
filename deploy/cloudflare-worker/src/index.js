/**
 * OpenUU 9-Digit Device Code Directory Worker (Cloudflare Workers + D1 Serverless SQLite)
 * Hardened with Zero-Knowledge Anti-Enumeration (`X-OpenUU-Pin-Proof`),
 * 256-bit `endpoint_id` Trusted-Peer Lookup, and D1 Per-IP Brute-Force Rate Limiting.
 */

const MAX_TICKET_LEN = 8192;
const MAX_CLOCK_SKEW_MS = 10 * 60 * 1000; // 10 minutes
const HEARTBEAT_WRITE_MIN_INTERVAL_MS = 14 * 60 * 1000; // 14 minutes (throttle unchanged 5m heartbeats -> write every ~15m)
const ONLINE_TTL_MS = 30 * 60 * 1000;     // 30 minutes (covers ~15m D1 write cadence + up to 2 dropped 5m heartbeats)
const STALE_EVICT_MS = 30 * 24 * 3600 * 1000; // 30 days
const MAX_BATCH_ITEMS = 32;

const MAX_CODE_PIN_FAILURES = 5;          // Per target 9-digit code: 5 wrong PINs -> 5m PIN freeze (returns identical 401!)
const MAX_IP_RESOLVE_FAILURES = 20;       // Per client IP (CGNAT-friendly): 20 failed lookups -> 5m IP 429 lockout
const FAIL_WINDOW_MS = 5 * 60 * 1000;     // 5 minutes
const LOCKOUT_MS = 5 * 60 * 1000;         // 5 minutes

const UNIFIED_ERR_MSG = "设备代码不存在或访问密码错误";
const RATE_LIMIT_MSG = "尝试次数过多，请稍后再试";

let schemaInitialized = false;

async function ensureSchema(db) {
  if (schemaInitialized) return;
  await db.batch([
    db.prepare(`
      CREATE TABLE IF NOT EXISTS devices (
        device_code TEXT PRIMARY KEY,
        device_id TEXT NOT NULL,
        device_name TEXT NOT NULL,
        endpoint_id TEXT NOT NULL,
        pubkey_hex TEXT NOT NULL,
        pin_proof_hex TEXT NOT NULL DEFAULT '',
        ticket TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL
      )
    `),
    db.prepare(`
      CREATE INDEX IF NOT EXISTS idx_devices_pubkey ON devices(pubkey_hex)
    `),
    db.prepare(`
      CREATE INDEX IF NOT EXISTS idx_devices_endpoint ON devices(endpoint_id)
    `),
    db.prepare(`
      CREATE TABLE IF NOT EXISTS rate_limits (
        ip_hash TEXT PRIMARY KEY,
        fail_count INTEGER NOT NULL,
        window_start_ms INTEGER NOT NULL,
        locked_until_ms INTEGER NOT NULL
      )
    `),
  ]);
  // In-place migration for existing D1 deployments created before `pin_proof_hex`
  try {
    await db.prepare("ALTER TABLE devices ADD COLUMN pin_proof_hex TEXT NOT NULL DEFAULT ''").run();
  } catch {
    // Column already exists
  }
  schemaInitialized = true;
}

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "content-type": "application/json; charset=utf-8",
      "access-control-allow-origin": "*",
      "access-control-allow-methods": "GET, HEAD, POST, OPTIONS",
      "access-control-allow-headers": "content-type, x-openuu-pin-proof, range",
    },
  });
}

function unifiedAuthErrorResponse() {
  return jsonResponse(
    {
      found: false,
      device_code: "",
      device_id: "",
      device_name: "",
      endpoint_id: "",
      ticket: "",
      updated_at_ms: 0,
      online: false,
      error: "invalid_code_or_pin",
      message: UNIFIED_ERR_MSG,
    },
    401
  );
}

function rateLimitedResponse() {
  return jsonResponse(
    {
      found: false,
      device_code: "",
      device_id: "",
      device_name: "",
      endpoint_id: "",
      ticket: "",
      updated_at_ms: 0,
      online: false,
      error: "rate_limited",
      message: RATE_LIMIT_MSG,
    },
    429
  );
}

function normalizeCode(raw) {
  if (typeof raw !== "string") return "";
  const trimmed = raw.trim();
  if (!/^[0-9\s-]+$/.test(trimmed)) return "";
  return trimmed.replace(/[^0-9]/g, "");
}

function normalizeHex64(raw) {
  if (typeof raw !== "string") return "";
  const clean = raw.trim().toLowerCase();
  return /^[0-9a-f]{64}$/.test(clean) ? clean : "";
}

function hexToBytes(hex) {
  if (typeof hex !== "string") return null;
  const clean = hex.trim().toLowerCase();
  if (clean.length === 0 || clean.length % 2 !== 0 || !/^[0-9a-f]+$/.test(clean)) {
    return null;
  }
  const out = new Uint8Array(clean.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

function bytesToHex(bytes) {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

function timingSafeEqualStr(a, b) {
  const enc = new TextEncoder();
  const ba = enc.encode(a);
  const bb = enc.encode(b);
  if (ba.byteLength !== bb.byteLength || ba.byteLength === 0) {
    return false;
  }
  return crypto.subtle.timingSafeEqual(ba, bb);
}

async function hashClientIp(request) {
  const ip =
    request.headers.get("CF-Connecting-IP") ||
    request.headers.get("X-Forwarded-For") ||
    "unknown";
  const data = new TextEncoder().encode(`openuu-ip-rl-v1:${ip}`);
  const digest = await crypto.subtle.digest("SHA-256", data);
  return bytesToHex(new Uint8Array(digest));
}

async function isKeyLockedOut(db, rlKey, now) {
  const row = await db
    .prepare("SELECT locked_until_ms FROM rate_limits WHERE ip_hash = ?")
    .bind(rlKey)
    .first();
  return Boolean(row && Number(row.locked_until_ms) > now);
}

async function recordKeyFailures(db, rlKey, delta, threshold, now) {
  if (delta <= 0) return false;
  const row = await db
    .prepare("SELECT fail_count, window_start_ms, locked_until_ms FROM rate_limits WHERE ip_hash = ?")
    .bind(rlKey)
    .first();

  let count = delta;
  let winStart = now;
  if (row && now - Number(row.window_start_ms) <= FAIL_WINDOW_MS) {
    count = Number(row.fail_count) + delta;
    winStart = Number(row.window_start_ms);
  }
  const prevLocked = row ? Number(row.locked_until_ms) : 0;
  const lockedUntil = count >= threshold ? Math.max(prevLocked, now + LOCKOUT_MS) : prevLocked;

  await db
    .prepare(`
      INSERT INTO rate_limits (ip_hash, fail_count, window_start_ms, locked_until_ms)
      VALUES (?, ?, ?, ?)
      ON CONFLICT(ip_hash) DO UPDATE SET
        fail_count = excluded.fail_count,
        window_start_ms = excluded.window_start_ms,
        locked_until_ms = excluded.locked_until_ms
    `)
    .bind(rlKey, count, winStart, lockedUntil)
    .run();

  return lockedUntil > now;
}

async function clearKeyFailures(db, rlKey) {
  await db.prepare("DELETE FROM rate_limits WHERE ip_hash = ?").bind(rlKey).run();
}

export async function deriveDeviceCode(pubkeyBytes) {
  const prefix = new TextEncoder().encode("openuu-device-code-v1:");
  const combined = new Uint8Array(prefix.length + pubkeyBytes.length);
  combined.set(prefix, 0);
  combined.set(pubkeyBytes, prefix.length);
  const digest = await crypto.subtle.digest("SHA-256", combined);
  const view = new DataView(digest);
  const num = view.getBigUint64(0, false);
  return 100_000_000n + (num % 900_000_000n);
}

async function verifyEd25519Signature(pubkeyBytes, sigBytes, messageStr) {
  try {
    const key = await crypto.subtle.importKey(
      "raw",
      pubkeyBytes,
      { name: "Ed25519" },
      false,
      ["verify"]
    );
    const msgBytes = new TextEncoder().encode(messageStr);
    return await crypto.subtle.verify("Ed25519", key, sigBytes, msgBytes);
  } catch {
    return false;
  }
}

async function handleHealth(env) {
  await ensureSchema(env.DB);
  return jsonResponse({
    status: "ok",
    service: "openuu-coord-cloudflare",
  });
}

async function handleRegister(request, env) {
  await ensureSchema(env.DB);

  let req;
  try {
    req = await request.json();
  } catch {
    return jsonResponse({ ok: false, assigned_code: "", message: "invalid JSON body" }, 400);
  }

  const normCode = normalizeCode(req.device_code);
  if (normCode.length !== 9) {
    return jsonResponse({ ok: false, assigned_code: "", message: "device_code must be 9 digits" }, 400);
  }

  const ticket = typeof req.ticket === "string" ? req.ticket : "";
  if (!ticket || ticket.length > MAX_TICKET_LEN) {
    return jsonResponse({ ok: false, assigned_code: "", message: "invalid ticket length" }, 400);
  }

  const now = Date.now();
  const ts = Number(req.timestamp_ms ?? 0);
  if (!Number.isFinite(ts) || Math.abs(now - ts) > MAX_CLOCK_SKEW_MS) {
    return jsonResponse({ ok: false, assigned_code: "", message: "timestamp out of 10-minute window" }, 401);
  }

  const pubkeyBytes = hexToBytes(req.pubkey_hex);
  if (!pubkeyBytes || pubkeyBytes.length !== 32) {
    return jsonResponse({ ok: false, assigned_code: "", message: "Ed25519 pubkey must be 32 bytes" }, 400);
  }

  const sigBytes = hexToBytes(req.signature_hex);
  if (!sigBytes || sigBytes.length !== 64) {
    return jsonResponse({ ok: false, assigned_code: "", message: "Ed25519 signature must be 64 bytes" }, 400);
  }

  const endpointId = String(req.endpoint_id ?? "");
  const pinProofHex = normalizeHex64(req.pin_proof_hex);
  const msgV2 = `openuu-coord-v2:${normCode}:${endpointId}:${ticket}:${ts}:${pinProofHex}`;
  const msgV1 = `openuu-coord-v1:${normCode}:${endpointId}:${ticket}:${ts}`;

  const valid =
    (pinProofHex && (await verifyEd25519Signature(pubkeyBytes, sigBytes, msgV2))) ||
    (await verifyEd25519Signature(pubkeyBytes, sigBytes, msgV1));
  if (!valid) {
    return jsonResponse({ ok: false, assigned_code: "", message: "Ed25519 signature verification failed" }, 401);
  }

  const canonicalPk = bytesToHex(pubkeyBytes);
  const deviceId = String(req.device_id ?? "").slice(0, 128);
  const deviceName = String(req.device_name ?? "OpenUU-Mac").slice(0, 128);

  const ownedRow = await env.DB.prepare(
    "SELECT device_code, device_id, device_name, endpoint_id, pubkey_hex, pin_proof_hex, ticket, updated_at_ms FROM devices WHERE pubkey_hex = ? LIMIT 1"
  )
    .bind(canonicalPk)
    .first();

  let finalCode = null;
  let existingRow = null;

  if (ownedRow?.device_code) {
    finalCode = String(ownedRow.device_code);
    existingRow = ownedRow;
  } else {
    const baseCodeNum = await deriveDeviceCode(pubkeyBytes);
    for (let offset = 0n; offset < 64n; offset++) {
      const num = 100_000_000n + ((baseCodeNum - 100_000_000n + offset) % 900_000_000n);
      const cand = num.toString().padStart(9, "0");
      const existing = await env.DB.prepare(
        "SELECT device_code, device_id, device_name, endpoint_id, pubkey_hex, pin_proof_hex, ticket, updated_at_ms FROM devices WHERE device_code = ?"
      )
        .bind(cand)
        .first();

      if (
        !existing ||
        existing.pubkey_hex === canonicalPk ||
        now - Number(existing.updated_at_ms) > STALE_EVICT_MS
      ) {
        finalCode = cand;
        existingRow = existing || null;
        break;
      }
    }
  }

  if (!finalCode) {
    return jsonResponse(
      { ok: false, assigned_code: "", message: "unable to allocate collision-free 9-digit code" },
      409
    );
  }

  if (existingRow && existingRow.pubkey_hex === canonicalPk) {
    const prevUpdatedAt = Number(existingRow.updated_at_ms ?? 0);
    const sameEndpoint = String(existingRow.endpoint_id ?? "") === endpointId;
    const payloadUnchanged =
      sameEndpoint &&
      String(existingRow.device_id ?? "") === deviceId &&
      String(existingRow.device_name ?? "") === deviceName &&
      String(existingRow.pin_proof_hex ?? "") === pinProofHex &&
      String(existingRow.ticket ?? "") === ticket;

    if (payloadUnchanged) {
      if (now >= prevUpdatedAt && now - prevUpdatedAt < HEARTBEAT_WRITE_MIN_INTERVAL_MS) {
        return jsonResponse({
          ok: true,
          assigned_code: finalCode,
          message: "registered",
        });
      }
      // Touch zero indexed columns so D1 bills 1 row_written instead of 3.
      await env.DB.prepare("UPDATE devices SET updated_at_ms = ? WHERE device_code = ?")
        .bind(now, finalCode)
        .run();
    } else if (sameEndpoint) {
      // Touch zero indexed columns (device_code / pubkey_hex / endpoint_id) so D1 bills 1 row_written instead of 3.
      await env.DB.prepare(`
        UPDATE devices
        SET device_id = ?, device_name = ?, pin_proof_hex = ?, ticket = ?, updated_at_ms = ?
        WHERE device_code = ?
      `)
        .bind(deviceId, deviceName, pinProofHex, ticket, now, finalCode)
        .run();
    } else {
      await env.DB.prepare(`
        UPDATE devices
        SET device_id = ?, device_name = ?, endpoint_id = ?, pin_proof_hex = ?, ticket = ?, updated_at_ms = ?
        WHERE device_code = ?
      `)
        .bind(deviceId, deviceName, endpointId, pinProofHex, ticket, now, finalCode)
        .run();
    }
  } else {
    await env.DB.prepare(`
      INSERT INTO devices (device_code, device_id, device_name, endpoint_id, pubkey_hex, pin_proof_hex, ticket, updated_at_ms)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(device_code) DO UPDATE SET
        device_id = excluded.device_id,
        device_name = excluded.device_name,
        endpoint_id = excluded.endpoint_id,
        pubkey_hex = excluded.pubkey_hex,
        pin_proof_hex = excluded.pin_proof_hex,
        ticket = excluded.ticket,
        updated_at_ms = excluded.updated_at_ms
    `)
      .bind(finalCode, deviceId, deviceName, endpointId, canonicalPk, pinProofHex, ticket, now)
      .run();
  }

  return jsonResponse({
    ok: true,
    assigned_code: finalCode,
    message: "registered",
  });
}

async function handleResolve(request, rawCode, env) {
  await ensureSchema(env.DB);
  const now = Date.now();
  const ipKey = `ip:${await hashClientIp(request)}`;

  if (await isKeyLockedOut(env.DB, ipKey, now)) {
    return rateLimitedResponse();
  }

  const code = normalizeCode(rawCode);
  const providedProof = normalizeHex64(request.headers.get("X-OpenUU-Pin-Proof") || "");

  if (code.length !== 9 || !providedProof) {
    const ipLocked = await recordKeyFailures(env.DB, ipKey, 1, MAX_IP_RESOLVE_FAILURES, now);
    return ipLocked ? rateLimitedResponse() : unifiedAuthErrorResponse();
  }

  const codeKey = `code:${code}`;
  const codeRlRow = await env.DB.prepare(
    "SELECT locked_until_ms FROM rate_limits WHERE ip_hash = ?"
  )
    .bind(codeKey)
    .first();
  const codePinFrozen = Boolean(codeRlRow && Number(codeRlRow.locked_until_ms) > now);

  const rec = await env.DB.prepare(
    "SELECT device_code, device_id, device_name, endpoint_id, pin_proof_hex, ticket, updated_at_ms FROM devices WHERE device_code = ?"
  )
    .bind(code)
    .first();

  const storedProof = normalizeHex64(rec?.pin_proof_hex || "");
  const updatedAt = Number(rec?.updated_at_ms ?? 0);
  const isOnline = Boolean(rec && now - updatedAt <= ONLINE_TTL_MS);
  // If remote Host is on an older build without `pin_proof_hex` (`!storedProof`), allow resolve and verify PIN during QUIC Hello!
  const proofMatches = Boolean(
    !codePinFrozen && rec && (!storedProof || timingSafeEqualStr(storedProof, providedProof))
  );

  // Zero-oracle guarantee: identical 401 response whether code doesn't exist, is offline, PIN is wrong, or code PIN is frozen!
  if (!rec || !isOnline || !proofMatches) {
    if (rec && !proofMatches) {
      await recordKeyFailures(env.DB, codeKey, 1, MAX_CODE_PIN_FAILURES, now);
    }
    const ipLocked = await recordKeyFailures(env.DB, ipKey, 1, MAX_IP_RESOLVE_FAILURES, now);
    return ipLocked ? rateLimitedResponse() : unifiedAuthErrorResponse();
  }

  if (codeRlRow) {
    await clearKeyFailures(env.DB, codeKey);
  }
  return jsonResponse({
    found: true,
    device_code: String(rec.device_code),
    device_id: String(rec.device_id),
    device_name: String(rec.device_name),
    endpoint_id: String(rec.endpoint_id),
    ticket: String(rec.ticket),
    updated_at_ms: updatedAt,
    online: true,
  });
}

async function handleResolveEndpoint(request, rawEndpointId, env) {
  await ensureSchema(env.DB);
  const now = Date.now();
  const ipKey = `ip:${await hashClientIp(request)}`;

  if (await isKeyLockedOut(env.DB, ipKey, now)) {
    return rateLimitedResponse();
  }

  // `endpoint_id` is a 256-bit Ed25519 public key (64 hex chars -> 2^256 space, un-enumerable)
  const epId = normalizeHex64(rawEndpointId);
  if (!epId) {
    return unifiedAuthErrorResponse();
  }

  const rec = await env.DB.prepare(
    "SELECT device_code, device_id, device_name, endpoint_id, ticket, updated_at_ms FROM devices WHERE endpoint_id = ? LIMIT 1"
  )
    .bind(epId)
    .first();

  const updatedAt = Number(rec?.updated_at_ms ?? 0);
  if (!rec || now - updatedAt > ONLINE_TTL_MS) {
    return unifiedAuthErrorResponse();
  }

  return jsonResponse({
    found: true,
    device_code: String(rec.device_code),
    device_id: String(rec.device_id),
    device_name: String(rec.device_name),
    endpoint_id: String(rec.endpoint_id),
    ticket: String(rec.ticket),
    updated_at_ms: updatedAt,
    online: true,
  });
}

async function handleResolveBatch(request, env) {
  await ensureSchema(env.DB);
  const now = Date.now();
  const ipKey = `ip:${await hashClientIp(request)}`;

  if (await isKeyLockedOut(env.DB, ipKey, now)) {
    return rateLimitedResponse();
  }

  let body;
  try {
    body = await request.json();
  } catch {
    return jsonResponse({ items: [] }, 400);
  }

  const rawQueries = Array.isArray(body?.queries) ? body.queries.slice(0, MAX_BATCH_ITEMS) : [];
  if (rawQueries.length === 0) {
    return jsonResponse({ items: [] });
  }

  const epIds = [];
  const codePairs = []; // { qid, code, proof }
  for (const q of rawQueries) {
    const qid = String(q?.id ?? "");
    const ep = normalizeHex64(q?.endpoint_id ?? "");
    const code = normalizeCode(q?.device_code ?? "");
    const proof = normalizeHex64(q?.pin_proof_hex ?? "");
    if (ep && !epIds.includes(ep)) {
      epIds.push(ep);
    } else if (code.length === 9 && proof) {
      codePairs.push({ qid, code, proof });
    }
  }

  const byEndpoint = new Map();
  if (epIds.length > 0) {
    const ph = epIds.map(() => "?").join(", ");
    const { results } = await env.DB.prepare(
      `SELECT device_code, device_id, device_name, endpoint_id, updated_at_ms FROM devices WHERE endpoint_id IN (${ph})`
    )
      .bind(...epIds)
      .all();
    for (const r of results || []) {
      byEndpoint.set(String(r.endpoint_id).toLowerCase(), r);
    }
  }

  const byCode = new Map();
  if (codePairs.length > 0) {
    const uniqueCodes = [...new Set(codePairs.map((p) => p.code))];
    const ph = uniqueCodes.map(() => "?").join(", ");
    const { results } = await env.DB.prepare(
      `SELECT device_code, device_id, device_name, endpoint_id, pin_proof_hex, updated_at_ms FROM devices WHERE device_code IN (${ph})`
    )
      .bind(...uniqueCodes)
      .all();
    for (const r of results || []) {
      byCode.set(String(r.device_code), r);
    }
  }

  let authFailures = 0;
  const items = [];
  for (const q of rawQueries) {
    const qid = String(q?.id ?? "");
    const ep = normalizeHex64(q?.endpoint_id ?? "");
    const code = normalizeCode(q?.device_code ?? "");
    const proof = normalizeHex64(q?.pin_proof_hex ?? "");

    if (ep) {
      const r = byEndpoint.get(ep);
      const updatedAt = Number(r?.updated_at_ms ?? 0);
      const online = Boolean(r && now - updatedAt <= ONLINE_TTL_MS);
      items.push({
        id: qid,
        found: online,
        online,
        device_name: online ? String(r.device_name) : "",
        device_id: online ? String(r.device_id) : "",
      });
      continue;
    }

    if (code.length === 9 && proof) {
      const r = byCode.get(code);
      const storedProof = normalizeHex64(r?.pin_proof_hex || "");
      if (r && storedProof && timingSafeEqualStr(storedProof, proof)) {
        const updatedAt = Number(r.updated_at_ms ?? 0);
        const online = now - updatedAt <= ONLINE_TTL_MS;
        items.push({
          id: qid,
          found: online,
          online,
          device_name: online ? String(r.device_name) : "",
          device_id: online ? String(r.device_id) : "",
        });
        continue;
      }
      // Only penalize PIN brute-force against an existing registered device;
      // non-existent codes return the exact same `{ found: false, online: false }` with zero oracle leak!
      if (r) {
        authFailures += 1;
      }
    }

    items.push({
      id: qid,
      found: false,
      online: false,
      device_name: "",
      device_id: "",
    });
  }

  if (authFailures > 0) {
    const locked = await recordKeyFailures(env.DB, ipKey, authFailures, MAX_IP_RESOLVE_FAILURES, now);
    if (locked) {
      return rateLimitedResponse();
    }
  }

  return jsonResponse({ items });
}

function parseSemverParts(raw) {
  if (typeof raw !== "string") return null;
  let clean = raw.trim().replace(/^[vV]+/, "");
  const plusIdx = clean.indexOf("+");
  if (plusIdx >= 0) clean = clean.slice(0, plusIdx);
  const dashIdx = clean.indexOf("-");
  const coreStr = dashIdx >= 0 ? clean.slice(0, dashIdx) : clean;
  const preStr = dashIdx >= 0 ? clean.slice(dashIdx + 1) : "";
  const nums = coreStr.split(".");
  if (nums.length === 0) return null;
  const maj = Number.parseInt(nums[0], 10);
  const min = nums.length > 1 ? Number.parseInt(nums[1], 10) : 0;
  const pat = nums.length > 2 ? Number.parseInt(nums[2], 10) : 0;
  if (!Number.isFinite(maj) || !Number.isFinite(min) || !Number.isFinite(pat)) return null;
  const pre = preStr ? preStr.split(".").filter(Boolean) : [];
  return { maj, min, pat, pre };
}

function compareSemver(aRaw, bRaw) {
  const a = parseSemverParts(aRaw);
  const b = parseSemverParts(bRaw);
  if (!a && !b) return 0;
  if (!a) return -1;
  if (!b) return 1;
  if (a.maj !== b.maj) return a.maj - b.maj;
  if (a.min !== b.min) return a.min - b.min;
  if (a.pat !== b.pat) return a.pat - b.pat;
  // SemVer 2.0.0: release without prerelease > release with prerelease
  if (a.pre.length === 0 && b.pre.length === 0) return 0;
  if (a.pre.length === 0) return 1;
  if (b.pre.length === 0) return -1;
  const len = Math.max(a.pre.length, b.pre.length);
  for (let i = 0; i < len; i++) {
    if (i >= a.pre.length) return -1;
    if (i >= b.pre.length) return 1;
    const ai = a.pre[i];
    const bi = b.pre[i];
    if (ai === bi) continue;
    const aNum = /^\d+$/.test(ai);
    const bNum = /^\d+$/.test(bi);
    if (aNum && bNum) return Number(ai) - Number(bi);
    if (aNum) return -1;
    if (bNum) return 1;
    return ai < bi ? -1 : 1;
  }
  return 0;
}

const SAFE_TAG_RE = /^v?\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const SAFE_ASSET_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,199}$/;

function parseReleaseAssetPath(subpath) {
  const parts = subpath.split("/").filter(Boolean);
  if (parts.length !== 2) return null;
  let tag, name;
  try {
    tag = decodeURIComponent(parts[0]);
    name = decodeURIComponent(parts[1]);
  } catch {
    return null;
  }
  if (!SAFE_TAG_RE.test(tag) || !SAFE_ASSET_RE.test(name) || name.includes("..")) {
    return null;
  }
  return { tag, name };
}

function guessAssetContentType(name) {
  const lower = name.toLowerCase();
  if (lower.endsWith(".dmg")) return "application/x-apple-diskimage";
  if (lower.endsWith(".exe")) return "application/vnd.microsoft.portable-executable";
  if (lower.endsWith(".msi")) return "application/x-msi";
  if (lower.endsWith(".zip")) return "application/zip";
  if (lower.endsWith(".apk")) return "application/vnd.android.package-archive";
  if (lower.endsWith(".txt")) return "text/plain; charset=utf-8";
  return "application/octet-stream";
}

function applyDownloadHeaders(headers, name, mirrorId) {
  if (!headers.has("content-type")) {
    headers.set("content-type", guessAssetContentType(name));
  }
  headers.set("content-disposition", `attachment; filename="${name}"`);
  headers.set("cache-control", "public, max-age=31536000, immutable");
  headers.set("accept-ranges", "bytes");
  headers.set("access-control-allow-origin", "*");
  headers.set("access-control-allow-methods", "GET, HEAD, OPTIONS");
  headers.set("access-control-allow-headers", "range, if-none-match, if-modified-since");
  headers.set(
    "access-control-expose-headers",
    "content-length, content-range, accept-ranges, etag, x-openuu-mirror"
  );
  headers.set("x-openuu-mirror", mirrorId);
}

async function handleDownloadProxy(request, subpath) {
  const parsed = parseReleaseAssetPath(subpath);
  if (!parsed) {
    return jsonResponse({ error: "invalid_release_asset_path" }, 400);
  }
  const { tag, name } = parsed;
  const ghUrl = `https://github.com/onekb/OpenUU/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(name)}`;

  const reqHeaders = new Headers({
    "User-Agent": "OpenUU-Coord-Worker/0.9.9",
  });
  for (const h of ["range", "if-none-match", "if-modified-since"]) {
    const val = request.headers.get(h);
    if (val) reqHeaders.set(h, val);
  }

  let upstream;
  try {
    upstream = await fetch(ghUrl, {
      method: request.method === "HEAD" ? "HEAD" : "GET",
      headers: reqHeaders,
      redirect: "follow",
      cf: {
        cacheEverything: true,
        cacheTtlByStatus: {
          "200-299": 2592000,
          "404": 60,
        },
      },
    });
  } catch (e) {
    return jsonResponse({ error: `proxy_fetch_failed: ${String(e?.message || e)}` }, 502);
  }

  if (upstream.status === 404) {
    return jsonResponse({ error: "asset_not_found" }, 404);
  }
  if (!upstream.ok && upstream.status !== 206 && upstream.status !== 304) {
    return jsonResponse({ error: `github_upstream_${upstream.status}` }, 502);
  }

  const outHeaders = new Headers();
  for (const h of [
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "etag",
    "last-modified",
  ]) {
    const val = upstream.headers.get(h);
    if (val) outHeaders.set(h, val);
  }
  applyDownloadHeaders(outHeaders, name, "cf_proxy");

  return new Response(request.method === "HEAD" ? null : upstream.body, {
    status: upstream.status,
    headers: outHeaders,
  });
}

async function handleR2Download(request, subpath, env, ctx) {
  if (!env.RELEASES_R2) {
    return jsonResponse({ error: "r2_not_configured" }, 503);
  }
  const parsed = parseReleaseAssetPath(subpath);
  if (!parsed) {
    return jsonResponse({ error: "invalid_release_asset_path" }, 400);
  }
  const { tag, name } = parsed;
  const key = `${tag}/${name}`;

  if (request.method === "HEAD") {
    const head = await env.RELEASES_R2.head(key);
    if (!head) {
      return jsonResponse({ error: "asset_not_found_in_r2" }, 404);
    }
    const headers = new Headers();
    head.writeHttpMetadata(headers);
    headers.set("content-length", String(head.size));
    if (head.httpEtag) headers.set("etag", head.httpEtag);
    applyDownloadHeaders(headers, name, "r2");
    return new Response(null, { status: 200, headers });
  }

  const hasRange = request.headers.has("range");
  const cache = caches.default;
  const cacheKey = new Request(request.url, { method: "GET" });

  if (!hasRange) {
    const cached = await cache.match(cacheKey);
    if (cached) return cached;
  }

  const obj = await env.RELEASES_R2.get(
    key,
    hasRange ? { range: request.headers } : undefined
  );
  if (!obj) {
    return jsonResponse({ error: "asset_not_found_in_r2" }, 404);
  }

  const headers = new Headers();
  obj.writeHttpMetadata(headers);
  if (obj.httpEtag) headers.set("etag", obj.httpEtag);

  let status = 200;
  if (hasRange && obj.range) {
    let offset = 0;
    let length = obj.size;
    if (typeof obj.range.suffix === "number") {
      length = Math.min(obj.size, obj.range.suffix);
      offset = obj.size - length;
    } else {
      offset = obj.range.offset ?? 0;
      length = obj.range.length ?? Math.max(0, obj.size - offset);
    }
    const end = Math.max(offset, offset + length - 1);
    headers.set("content-range", `bytes ${offset}-${end}/${obj.size}`);
    headers.set("content-length", String(length));
    status = 206;
  } else {
    headers.set("content-length", String(obj.size));
  }

  applyDownloadHeaders(headers, name, "r2");
  const resp = new Response(obj.body, { status, headers });

  if (!hasRange && status === 200 && obj.size <= 128 * 1024 * 1024 && ctx?.waitUntil) {
    ctx.waitUntil(cache.put(cacheKey, resp.clone()));
  }

  return resp;
}

async function handleLatestRelease(reqUrl, env) {
  try {
    const forceRefresh = reqUrl?.searchParams?.get("refresh") === "1";
    const rawChannel = (reqUrl?.searchParams?.get("channel") || "stable").trim().toLowerCase();
    const channel = rawChannel === "beta" || rawChannel === "prerelease" ? "beta" : "stable";
    const bucket = forceRefresh ? Date.now() : Math.floor(Date.now() / 60000);
    const ghUrl =
      channel === "beta"
        ? `https://api.github.com/repos/onekb/OpenUU/releases?per_page=15&_b=${bucket}`
        : `https://api.github.com/repos/onekb/OpenUU/releases/latest?_b=${bucket}`;
    const upstream = await fetch(ghUrl, {
      headers: {
        Accept: "application/vnd.github+json",
        "User-Agent": "OpenUU-Coord-Worker/0.9.9",
      },
      cf: {
        cacheEverything: !forceRefresh,
        cacheTtl: forceRefresh ? 0 : 60,
      },
    });
    if (!upstream.ok) {
      return jsonResponse({ error: `github_upstream_${upstream.status}` }, 502);
    }
    const payload = await upstream.json();
    let rel = null;
    if (channel === "beta" && Array.isArray(payload)) {
      const candidates = payload.filter((r) => r && !r.draft && typeof r.tag_name === "string" && r.tag_name.trim());
      for (const item of candidates) {
        if (!rel || compareSemver(item.tag_name, rel.tag_name) > 0) {
          rel = item;
        }
      }
      if (!rel) {
        return jsonResponse({ error: "no_release_found" }, 404);
      }
    } else {
      rel = payload;
    }

    const tagName = String(rel.tag_name || "").trim();
    const origin = reqUrl?.origin || "https://openuu.1kb.ren";
    const r2PublicBase = String(env?.R2_PUBLIC_BASE_URL || "").replace(/\/+$/, "");
    const rawAssets = Array.isArray(rel.assets) ? rel.assets : [];

    const assets = await Promise.all(
      rawAssets.map(async (a) => {
        const name = String(a.name || "");
        const githubUrl = String(a.browser_download_url || "");
        const mirrors = [];

        if (tagName && name && SAFE_TAG_RE.test(tagName) && SAFE_ASSET_RE.test(name)) {
          const encTag = encodeURIComponent(tagName);
          const encName = encodeURIComponent(name);
          let hasR2 = false;
          if (env?.RELEASES_R2) {
            try {
              hasR2 = Boolean(await env.RELEASES_R2.head(`${tagName}/${name}`));
            } catch {
              hasR2 = false;
            }
          }
          if (hasR2) {
            mirrors.push({
              id: "r2",
              label: "Cloudflare R2",
              url: r2PublicBase
                ? `${r2PublicBase}/${encTag}/${encName}`
                : `${origin}/v1/r2/${encTag}/${encName}`,
            });
          }
          mirrors.push({
            id: "cf_proxy",
            label: "Cloudflare CDN",
            url: `${origin}/v1/download/${encTag}/${encName}`,
          });
        }

        if (githubUrl) {
          mirrors.push({
            id: "github",
            label: "GitHub",
            url: githubUrl,
          });
        }

        return {
          name,
          size: Number(a.size || 0),
          browser_download_url: mirrors[0]?.url || githubUrl,
          github_download_url: githubUrl,
          download_urls: mirrors,
          digest: a.digest ? String(a.digest) : null,
        };
      })
    );

    return new Response(
      JSON.stringify({
        channel,
        tag_name: tagName,
        name: String(rel.name || ""),
        body: String(rel.body || ""),
        html_url: String(rel.html_url || "https://github.com/onekb/OpenUU/releases/latest"),
        published_at: String(rel.published_at || ""),
        draft: Boolean(rel.draft),
        prerelease: Boolean(rel.prerelease),
        assets,
      }),
      {
        status: 200,
        headers: {
          "content-type": "application/json; charset=utf-8",
          "cache-control": "public, max-age=30",
          "access-control-allow-origin": "*",
        },
      }
    );
  } catch (e) {
    return jsonResponse({ error: String(e?.message || e) }, 502);
  }
}

export default {
  async fetch(request, env, ctx) {
    if (request.method === "OPTIONS") {
      return jsonResponse({}, 204);
    }

    const url = new URL(request.url);
    const path = url.pathname.replace(/\/+$/, "") || "/";

    if (request.method === "GET" && path === "/health") {
      return handleHealth(env);
    }

    if (request.method === "GET" && path === "/v1/latest-release") {
      return handleLatestRelease(url, env);
    }

    if ((request.method === "GET" || request.method === "HEAD") && path.startsWith("/v1/download/")) {
      return handleDownloadProxy(request, path.slice("/v1/download/".length));
    }

    if ((request.method === "GET" || request.method === "HEAD") && path.startsWith("/v1/r2/")) {
      return handleR2Download(request, path.slice("/v1/r2/".length), env, ctx);
    }

    if (request.method === "POST" && path === "/v1/register") {
      return handleRegister(request, env);
    }

    if (request.method === "POST" && path === "/v1/resolve-batch") {
      return handleResolveBatch(request, env);
    }

    if (request.method === "GET" && path.startsWith("/v1/resolve-endpoint/")) {
      const epId = decodeURIComponent(path.slice("/v1/resolve-endpoint/".length));
      return handleResolveEndpoint(request, epId, env);
    }

    if (request.method === "GET" && path.startsWith("/v1/resolve/")) {
      const code = decodeURIComponent(path.slice("/v1/resolve/".length));
      return handleResolve(request, code, env);
    }

    if (!path.startsWith("/v1/") && env.ASSETS) {
      return env.ASSETS.fetch(request);
    }

    if (request.method === "GET" && path === "/") {
      return handleHealth(env);
    }

    return jsonResponse({ error: "not found" }, 404);
  },
};
