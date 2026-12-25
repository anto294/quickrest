// @ts-check
// A stand-in for Docker in the end-to-end tests: on a socket of its own (docker.sock in E2E_ROOT)
// it tells the containers written in docker.json, beside it, read again at each question: the
// tests write there what they need. A program run in a container writes one line of SQL.
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");

const root = /** @type {string} */ (process.env.E2E_ROOT);
// What a dump gives, whichever its database.
const DUMP = "CREATE ROLE shop;\n";

/** A piece of what a program writes, as Docker sends it: which output, how long, what. */
function piece(output, text) {
  const head = Buffer.alloc(8);
  head[0] = output;
  head.writeUInt32BE(Buffer.byteLength(text), 4);
  return Buffer.concat([head, Buffer.from(text)]);
}

http.createServer((request, response) => {
  const { list, whole } = JSON.parse(fs.readFileSync(path.join(root, "docker.json"), "utf8"));
  const [, one] = /^\/containers\/([0-9a-f]+)\/json$/.exec(request.url || "") || [];
  const say = (status, body) => response.writeHead(status, { "Content-Type": "application/json" }).end(JSON.stringify(body));
  if (request.url === "/containers/json?all=1") return say(200, list);
  if (one && whole[one]) return say(200, whole[one]);
  if (request.method === "POST" && /^\/containers\/[^/]+\/exec$/.test(request.url || "")) return say(201, { Id: "d0" });
  if (request.url === "/exec/d0/start") return response.writeHead(200, { "Content-Type": "application/vnd.docker.raw-stream" }).end(piece(1, DUMP));
  if (request.url === "/exec/d0/json") return say(200, { Running: false, ExitCode: 0 });
  return say(404, { message: "page not found" });
}).listen(path.join(root, "docker.sock"));
