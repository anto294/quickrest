// @ts-check
// A stand-in for Docker in the end-to-end tests: on a socket of its own (docker.sock in E2E_ROOT)
// it tells the containers written in docker.json, beside it, read again at each question: the
// tests write there what they need. A program run in a container writes one line of SQL. One that it is
// asked to stop or to start is so from then on, and docker.log, beside it, has what it was asked: "stop shop-app-1".
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");

const root = /** @type {string} */ (process.env.E2E_ROOT);
// What a dump gives, whichever its database.
const DUMP = "CREATE ROLE shop;\n";
// What each container that was stopped or started is since, by its ID.
const states = new Map();
// What can be asked of one, and what it is from then on.
const ASKED = [
  { word: "stop", state: "exited" },
  { word: "start", state: "running" },
  { word: "pause", state: "paused" },
  { word: "unpause", state: "running" },
];

/** A piece of what a program writes, as Docker sends it: which output, how long, what. */
function piece(output, text) {
  const head = Buffer.alloc(8);
  head[0] = output;
  head.writeUInt32BE(Buffer.byteLength(text), 4);
  return Buffer.concat([head, Buffer.from(text)]);
}

http.createServer((request, response) => {
  const { list, whole } = JSON.parse(fs.readFileSync(path.join(root, "docker.json"), "utf8"));
  for (const one of list) one.State = states.get(one.Id) || one.State;
  const [, id, what] = /^\/containers\/([0-9a-f]+)\/([a-z]+)(?:\?t=\d+)?$/.exec(request.url || "") || [];
  // Both are looked up, and nothing of the address itself is kept or written.
  const one = list.find((other) => other.Id === id);
  const asked = ASKED.find((other) => other.word === what);
  const say = (status, body) => response.writeHead(status, { "Content-Type": "application/json" }).end(JSON.stringify(body));
  if (request.url === "/containers/json?all=1") return say(200, list);
  if (one && what === "json") return say(200, { Id: one.Id, State: { Running: one.State !== "exited", Paused: one.State === "paused" }, ...whole[one.Id] });
  if (one && asked && request.method === "POST") {
    states.set(one.Id, asked.state);
    fs.appendFileSync(path.join(root, "docker.log"), `${asked.word} ${one.Names[0].slice(1)}\n`);
    return response.writeHead(204).end();
  }
  if (request.method === "POST" && /^\/containers\/[^/]+\/exec$/.test(request.url || "")) return say(201, { Id: "d0" });
  if (request.url === "/exec/d0/start") return response.writeHead(200, { "Content-Type": "application/vnd.docker.raw-stream" }).end(piece(1, DUMP));
  if (request.url === "/exec/d0/json") return say(200, { Running: false, ExitCode: 0 });
  return say(404, { message: "page not found" });
}).listen(path.join(root, "docker.sock"));
