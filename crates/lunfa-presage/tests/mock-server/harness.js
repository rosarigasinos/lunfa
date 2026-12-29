// Copyright 2026 Lunfa contributors
// SPDX-License-Identifier: AGPL-3.0-only
//
// Runs Signal's mock server (@signalapp/mock-server, the one Signal Desktop's
// integration tests use: Signal-Desktop/ts/test-mock/bootstrap.ts) for Lunfa's tests.
// Commands come in as JSON lines on stdin; each gets one JSON line back on stdout,
// with the same `id`. The first line out is `ready`, with what the client needs to
// trust this server. Logs go to stderr.

'use strict';

const fs = require('fs');
const path = require('path');
const readline = require('readline');
const WebSocket = require('ws');
const { Server, ReceiptType, ServiceIdKind } = require('@signalapp/mock-server');
const { Connection } = require('@signalapp/mock-server/src/server/ws/connection');
const { AtomicLinkingDataSchema } = require('@signalapp/mock-server/src/data/schemas');
const { decodeKyberPreKey, decodeSignedPreKey } = require('@signalapp/mock-server/src/crypto');
const { parseAuthHeader } = require('@signalapp/mock-server/src/util');
const { authenticatedGrpcRoute } = require('@signalapp/mock-server/src/server/grpc/utils/route');
const { org } = require('@signalapp/mock-server/protos/compiled');
const { Aci, Pni, PrivateKey } = require('@signalapp/libsignal-client');
const { generateRegistrationId } = require('@signalapp/mock-server/src/util');
const { router } = require('microrouter');
const { run } = require('micro');

const certs = path.join(path.dirname(require.resolve('@signalapp/mock-server/package.json')), 'certs');

const out = (line) => process.stdout.write(`${JSON.stringify(line)}\n`);
const log = (...args) => console.error('[mock]', ...args);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// Uploads to CDN 3 (tus) land in a folder of this run's own.
const scratch = fs.mkdtempSync(path.join(require('os').tmpdir(), 'lunfa-mock-'));
const server = new Server({ cdn3Path: scratch, updates2Path: scratch });
const phones = new Map(); // name -> PrimaryDevice
const desktops = new Map(); // phone name -> the Device Lunfa linked as
const unreadable = new Map(); // phone name -> errors decrypting what Lunfa sent

// Faults, set by `faults`:
// - `delay_min_ms`, `delay_max_ms`: every envelope the server hands to a device waits a
//   random time in that range first, so receipts and messages overlap Lunfa's own sends
//   the way they do on a real network.
// - `drop_every`: every nth envelope to a linked Lunfa, its connection drops a moment
//   after the envelope went out, maybe before Lunfa acknowledged it.
// - `stall`: the network goes dead, as after a suspend or a Wi-Fi switch: Lunfa's open
//   websockets go silent both ways and are never closed (`blackhole`), and new ones
//   hang until `stall` is false again. Those that went silent stay silent.
let faults = { delay_min_ms: 0, delay_max_ms: 0, drop_every: 0, stall: false };
// `kill_on_ack`: the process to kill (SIGKILL) the moment the next envelope to a Lunfa
// is acknowledged, as a crash would land right after it.
let killOnAck = null;
const sending = new Map(); // phone name -> its last text on the way
const lunfaSockets = new Set(); // Lunfa's open websockets (the `ws` objects)
let heldUpgrades = []; // new websockets waiting for the network to come back

// Makes `ws` a dead connection: nothing more goes either way, and no close comes.
function blackhole(ws) {
  if (ws.blackholed) return;
  ws.blackholed = true;
  ws._socket.pause();
  ws.send = () => {};
  ws.close = () => {};
  ws.ping = () => {};
  ws.emit('blackholed');
}
let toLunfa = 0;
const send = server.send.bind(server);
// Each Lunfa gets its envelopes in the order they were sent, one at a time, as Signal's
// server hands out a device's queue. Not in parallel: with the delays and redeliveries
// below, a backlog would then arrive shuffled, and libsignal's post-quantum ratchet
// (SPQR) refuses a message from too far back ("Key already requested"), so every later
// text from that sender is lost. Found by the soak (29/12): a harness artifact, not a
// Lunfa bug, because the real server keeps order.
const inOrder = new Map(); // a Lunfa's device -> its last envelope's delivery
server.send = (target, message) => {
  if (![...desktops.values()].includes(target)) return deliver(target, message);
  const next = (inOrder.get(target) ?? Promise.resolve()).then(() => deliver(target, message));
  inOrder.set(target, next.catch(() => {}));
  return next;
};
const deliver = async (target, message) => {
  const { delay_min_ms: min, delay_max_ms: max, drop_every: dropEvery } = faults;
  if (max > 0) {
    await sleep(min + Math.random() * (max - min));
  }
  // As Signal's server does, an envelope stays queued until the device acknowledges it:
  // one whose connection closed first goes out again on the next. (The mock server
  // alone would wait forever for that acknowledgement.)
  for (;;) {
    const socket = server.webSockets.get(target);
    if (!socket) {
      // A Lunfa between connections (killed, or reconnecting): wait for its next one.
      // The mock server's own queue for a device with no connection loses an envelope
      // that was in flight when the connection closed.
      if ([...desktops.values()].includes(target)) {
        await sleep(50);
        continue;
      }
      return send(target, message);
    }
    if (socket.ws.readyState !== WebSocket.OPEN) {
      // A closed connection not yet forgotten: one sent on it would wait forever.
      await sleep(50);
      continue;
    }
    if (socket.ws.blackholed) {
      // Waits for Lunfa to connect again, as Signal's server keeps it queued.
      await sleep(50);
      continue;
    }
    const closed = new Promise((resolve) => {
      socket.ws.once('close', () => resolve('closed'));
      socket.ws.once('blackholed', () => resolve('closed'));
    });
    const sent = send(target, message).then(() => 'acked');
    if (dropEvery > 0 && [...desktops.values()].includes(target)) {
      toLunfa += 1;
      if (toLunfa % dropEvery === 0) {
        setTimeout(() => socket.close(1011), Math.random() * 3);
      }
    }
    if ((await Promise.race([sent, closed])) === 'acked') {
      if (killOnAck !== null && [...desktops.values()].includes(target)) {
        process.kill(killOnAck, 'SIGKILL');
        log('killed Lunfa as it acknowledged an envelope');
        killOnAck = null;
      }
      return;
    }
    await sleep(10);
  }
};

// libsignal-service-rs talks HTTP/1.1, so its websockets come as HTTP/1.1 upgrades;
// the mock server itself only takes HTTP/2 extended CONNECT (RFC 8441), as Desktop
// uses. Same Connection class either way.
function acceptHttp1Websockets(https) {
  const wss = new WebSocket.Server({ noServer: true });
  https.on('upgrade', (req, socket, head) => {
    const upgrade = () => wss.handleUpgrade(req, socket, head, (ws) => {
      lunfaSockets.add(ws);
      ws.once('close', () => lunfaSockets.delete(ws));
      const conn = new Connection(req, ws, server);
      conn.start(ws).catch((error) => {
        ws.close();
        log('websocket error', error);
      });
    });
    log(`websocket ${req.url.split('?')[0]}${faults.stall ? ' held' : ''}`);
    if (faults.stall) heldUpgrades.push(upgrade);
    else upgrade();
  });
}

// libsignal-service-rs finishes a link with an HTTP `PUT /v1/devices/link`, logging in
// with the phone number, as Signal's server allows; the mock server takes it only on
// the websocket, logging in with the ACI (Desktop's way). This is the mock server's own
// websocket handler (src/server/ws/connection.js), over HTTP and by number.
async function linkOverHttp(req, res) {
  const reply = (status, body) => {
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(JSON.stringify(body));
  };
  const { error, username, password } = parseAuthHeader(req.headers.authorization);
  if (error || !username || !password) return reply(400, { error: 'Invalid authorization header' });
  const primary = [...phones.values()].find(
    (p) => p.device.number === username || p.device.aci === username,
  );
  if (!primary) return reply(401, { error: 'Unknown account' });
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  const {
    verificationCode,
    accountAttributes,
    aciSignedPreKey,
    pniSignedPreKey,
    aciPqLastResortPreKey,
    pniPqLastResortPreKey,
  } = AtomicLinkingDataSchema.parse(JSON.parse(Buffer.concat(chunks).toString()));
  const device = await server.provisionDevice({
    aci: primary.device.aci,
    password,
    provisioningCode: verificationCode,
    registrationId: accountAttributes.registrationId,
    pniRegistrationId: accountAttributes.pniRegistrationId,
    capabilities: accountAttributes.capabilities,
  });
  device.encryptedName = Buffer.from(accountAttributes.name, 'base64');
  await server.updateDeviceKeys(device, ServiceIdKind.ACI, {
    lastResortKey: decodeKyberPreKey(aciPqLastResortPreKey),
    signedPreKey: decodeSignedPreKey(aciSignedPreKey),
  });
  if (device.pni != null) {
    await server.updateDeviceKeys(device, ServiceIdKind.PNI, {
      lastResortKey: decodeKyberPreKey(pniPqLastResortPreKey),
      signedPreKey: decodeSignedPreKey(pniSignedPreKey),
    });
  }
  return reply(200, {
    deviceId: device.deviceId,
    uuid: device.aci,
    pni: device.pni ? device.pni.replace(/^PNI:/, '') : undefined,
  });
}

// gRPC methods libsignal-service-rs calls that the mock server leaves out (Desktop
// still makes these calls on the websocket). Each follows the mock server's nearest
// method.
const missingGrpc = {
  // As KeysAnonymous/GetPreKeys (src/server/grpc/keys.js), logged in.
  'org.signal.chat.keys.Keys/GetPreKeys': async ({ targetIdentifier, deviceId }) => {
    const { identityType, uuid } = targetIdentifier;
    const target =
      identityType === org.signal.chat.common.IdentityType.IDENTITY_TYPE_PNI
        ? Pni.fromUuidBytes(Buffer.from(uuid))
        : Aci.fromUuidBytes(Buffer.from(uuid));
    const serviceId = target.getServiceIdString();
    const devices = (await server.getAllDevicesByServiceId(serviceId)).filter(
      (device) => deviceId == null || device.deviceId === deviceId,
    );
    if (devices.length === 0) return { response: { targetNotFound: {} } };
    const kind = devices[0].getServiceIdKind(serviceId);
    const identityKey = await devices[0].getIdentityKey(kind);
    const devicePreKeys = new Map();
    for (const device of devices) {
      const { signedPreKey, preKey, pqPreKey } = await device.popSingleUseKey(kind);
      devicePreKeys.set(device.deviceId, {
        ecSignedPreKey: {
          keyId: signedPreKey.keyId,
          publicKey: signedPreKey.publicKey.serialize(),
          signature: signedPreKey.signature,
        },
        ecOneTimePreKey: preKey
          ? { keyId: preKey.keyId, publicKey: preKey.publicKey.serialize() }
          : null,
        kemOneTimePreKey: {
          keyId: pqPreKey.keyId,
          publicKey: pqPreKey.publicKey.serialize(),
          signature: pqPreKey.signature,
        },
        registrationId: device.getCheckedRegistrationId(kind),
      });
    }
    return {
      response: {
        preKeys: {
          identityKey: identityKey.serialize(),
          devicePreKeys,
          unrestrictedUnidentifiedAccess: false,
          unidentifiedAccessKeyFingerprint: null,
        },
      },
    };
  },
};
const missingGrpcRoutes = router(
  ...Object.entries(missingGrpc).map(([endpoint, handler]) =>
    authenticatedGrpcRoute(server, endpoint, handler),
  ),
);

function routeMissing(https) {
  const [handler] = https.listeners('request');
  https.removeAllListeners('request');
  https.on('request', (req, res) => {
    // A dead network answers nothing; the request goes on once it's back.
    if (faults.stall) {
      log(`${req.method} ${req.url.split('?')[0]} held`);
      heldUpgrades.push(() => https.emit('request', req, res));
      return;
    }
    if (req.headers['content-type'] === 'application/grpc' && req.url.slice(1) in missingGrpc) {
      void run(req, res, missingGrpcRoutes);
      return;
    }
    if (req.method === 'PUT' && req.url === '/v1/devices/link') {
      linkOverHttp(req, res).catch((error) => {
        log('link failed', error);
        res.writeHead(500);
        res.end(String(error.message));
      });
      return;
    }
    handler(req, res);
  });
}

function addPhone(name, primary) {
  phones.set(name, primary);
  unreadable.set(name, []);
  // What the phone can't decrypt is the bug we look for: keep it instead of
  // failing the server's request.
  const handleEnvelope = primary.handleEnvelope.bind(primary);
  primary.handleEnvelope = async (...args) => {
    try {
      return await handleEnvelope(...args);
    } catch (error) {
      log(`${name} couldn't read an envelope:`, error.message);
      unreadable.get(name).push(String(error.message));
    }
  };
}

function phone(name) {
  const found = phones.get(name);
  if (!found) throw new Error(`no phone ${name}`);
  return found;
}

function desktop(name) {
  const found = desktops.get(name);
  if (!found) throw new Error(`${name} has no linked Lunfa`);
  return found;
}

const commands = {
  // A new account with its phone. `contacts` are names of phones made before it.
  // Answers what identifies the account, for the tests' checks on logs.
  async phone({ name, profile_name = name, contacts = [] }) {
    const primary = await server.createPrimaryDevice({
      profileName: profile_name,
      contacts: contacts.map(phone),
    });
    addPhone(name, primary);
    const { aci, pni, number } = primary.device;
    return { aci, pni: pni ? pni.replace(/^PNI:/, '') : null, number: number ?? null };
  },

  // Lunfa shows `url` as its QR code: `phone` scans it.
  async link({ phone: name, url }) {
    const provision = await server.waitForProvision();
    const device = await provision.complete({ provisionURL: url, primaryDevice: phone(name) });
    desktops.set(name, device);
    // Every phone gets a session with the new device, as Desktop's tests set them up
    // (Signal-Desktop/ts/test-mock/bootstrap.ts), so any of them can write first.
    for (const other of phones.values()) {
      await other.addSingleUseKey(device, await device.popSingleUseKey());
    }
    return { device_id: device.deviceId };
  },

  // `from` sends `text` to the Lunfa linked to `to`'s account.
  // With `wait: false`, answers before the text is delivered (it may be queued while the
  // network is dead); texts from one phone still go in order.
  async send_text({ from, to, text, timestamp = Date.now(), wait = true }) {
    const previous = sending.get(from) ?? Promise.resolve();
    const sent = previous.then(() => phone(from).sendText(desktop(to), text, { timestamp }));
    sending.set(from, sent.catch((error) => log(`${from}'s text failed:`, error.message)));
    if (wait) await sent;
    return { timestamp };
  },

  // From now on, `phone` answers each message with a delivery receipt, as a phone does
  // the moment it gets one. Those receipts reach Lunfa while it is still sending.
  // With `same_time`, each receipt is sent at its message's own time, as a phone may by
  // chance: presage keeps both in one chat by that time, and the receipt replaces the text.
  async auto_receipts({ phone: name, same_time = false }) {
    const primary = phone(name);
    const handle = primary.handleDataMessage.bind(primary);
    primary.handleDataMessage = (source, ...rest) => {
      handle(source, ...rest);
      const timestamp = Number(rest[3].timestamp);
      const at = same_time ? { timestamp } : {};
      primary
        .sendReceipt(source, { type: ReceiptType.Delivery, messageTimestamps: [timestamp], ...at })
        .catch((error) => log(`${name}'s receipt failed:`, error.message));
    };
    return {};
  },

  // `phone` is installed again, as after a new phone: a new identity key (so a new
  // safety number), a new registration id and keys on the server, and no sessions.
  // Sends to it get "stale devices" and fetch its new keys, as from Signal's server.
  async reinstall({ phone: name }) {
    const primary = phone(name);
    const key = PrivateKey.generate();
    const registrationId = generateRegistrationId();
    primary.privateKey = key;
    primary.publicKey = key.getPublicKey();
    primary.device.registrationId = registrationId;
    const identity = primary.identity.get(ServiceIdKind.ACI);
    await identity.updateIdentityKey(key);
    await identity.updateLocalRegistrationId(registrationId);
    identity.knownIdentities.clear();
    await identity.saveIdentity(primary.device.getAddressByKind(ServiceIdKind.ACI), primary.publicKey);
    primary.sessions.sessions.clear();
    await primary.device.setKeys(
      ServiceIdKind.ACI,
      await primary.generateKeys(primary.device, ServiceIdKind.ACI),
    );
    // As at a link: a session with each Lunfa, so it can write first.
    for (const device of desktops.values()) {
      await primary.addSingleUseKey(device, await device.popSingleUseKey());
    }
    return {};
  },

  // Kills `pid` as soon as the next envelope to a Lunfa is acknowledged.
  async kill_on_ack({ pid }) {
    killOnAck = pid;
    return {};
  },

  async faults(next) {
    faults = { ...faults, ...next };
    if (faults.stall) {
      for (const ws of lunfaSockets) blackhole(ws);
      log(`network dead: ${lunfaSockets.size} websockets silenced`);
    } else {
      log(`network back: ${heldUpgrades.length} websockets let through`);
      const held = heldUpgrades;
      heldUpgrades = [];
      for (const upgrade of held) upgrade();
    }
    return {};
  },

  // Every text `phone` has received since the last call, and what it couldn't read.
  async received({ phone: name }) {
    const primary = phone(name);
    const texts = [];
    while (primary.getMessageQueueSize() > 0) {
      const { body, dataMessage } = await primary.waitForMessage();
      texts.push({ body, timestamp: Number(dataMessage.timestamp) });
    }
    const errors = unreadable.get(name).splice(0);
    return { texts, unreadable: errors };
  },
};

async function main() {
  await server.listen(0, '127.0.0.1');
  acceptHttp1Websockets(server.https);
  routeMissing(server.https);
  const { port } = server.https.address();
  out({
    event: 'ready',
    url: `https://127.0.0.1:${port}/`,
    ca: fs.readFileSync(path.join(certs, 'ca-cert.pem'), 'utf8'),
    trust_root: JSON.parse(fs.readFileSync(path.join(certs, 'trust-root.json'), 'utf8')).publicKey,
    zk_public: JSON.parse(fs.readFileSync(path.join(certs, 'zk-params.json'), 'utf8')).publicParams,
  });
  const lines = readline.createInterface({ input: process.stdin });
  for await (const line of lines) {
    if (!line.trim()) continue;
    const { id, op, ...args } = JSON.parse(line);
    // Commands run side by side (a link waits while the test drives Lunfa).
    (async () => {
      try {
        const command = commands[op];
        if (!command) throw new Error(`unknown op ${op}`);
        out({ id, ok: await command(args) });
      } catch (error) {
        out({ id, error: String(error && error.stack ? error.stack : error) });
      }
    })();
  }
  await server.close();
  fs.rmSync(scratch, { recursive: true, force: true });
  process.exit(0);
}

main().catch((error) => {
  log(error);
  process.exit(1);
});
