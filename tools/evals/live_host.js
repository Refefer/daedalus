// Runs a live program once under node, standing in for the device's host calls.
// stdin: {prelude, script, ctx, state, attention, fetch_hosts, fixtures: {url-prefix: value}, notify_left, llm_left}
// (a fixture {__page: {title, text, links}} is a web page, anything else an API's JSON)
// A fixture {__js: "(arg, world, ctx) => value"} is worked out when asked: arg is the address or the tool's args, world an
// object kept between runs (stdin world, stdout world), for a pretend service with a state. tools: {name: value | {__js}}
// answers tool(); direct: {tool, args} only calls that tool's fixture (a tapped widget's tool action) and prints {result, world}.
// A test's run (live_test) also has stubs: {json, page, tool, ask, agent}, as voice_core::live::testing::Stubs answers them.
// The program's store is world.__store ({key: value}), so it is carried wherever the world is.
// stdout: {scene, state, calls: [[name, args, result]], logs, again, notifies: [[how, text]], llm_used, error}
const vm = require('vm');
const input = JSON.parse(require('fs').readFileSync(0, 'utf8'));
const levels = ['notice', 'chime', 'speak'];
const out = { calls: [], logs: [], state: null, again: null, notifies: [], scene: null, error: null, llm_used: 0 };
const stubs = input.stubs;
const world = input.world || {};
// A fixture's value: itself, or what its function makes of the question.
const answer = (fixture, arg) => (fixture && typeof fixture === 'object' && typeof fixture.__js === 'string'
  ? vm.runInNewContext('(' + fixture.__js + ')', { JSON, Math, Date, URL, URLSearchParams })(arg, world, input.ctx) : fixture);
// A tool's answer as tool() returns it.
function toolResult(s) {
  const plain = s && typeof s === 'object' && !Array.isArray(s) && ('text' in s || 'ok' in s);
  const text = typeof s === 'string' ? s : plain ? (typeof s.text === 'string' ? s.text : JSON.stringify(s.text ?? '')) : JSON.stringify(s);
  let parsed = null;
  try { parsed = JSON.parse(text); } catch (e) { /* not JSON */ }
  return { ok: !(plain && s.ok === false), text, json: parsed };
}
// The stub whose key is part of the address; the longest such key.
const stubFor = (map, url) => Object.keys(map || {}).filter((k) => k && url.includes(k)).sort((a, b) => b.length - a.length)[0];
let left = input.notify_left;
let llm = input.llm_left === undefined ? 1 : input.llm_left;
// A canned answer in the shape ask() was given ("string:120", "integer", "enum:a|b", [[item, n]], {...}).
const SUMMARY = 'Most commenters like the idea but doubt it holds up at scale; a few share war stories and one links a rival project.';
function fill(shape) {
  if (typeof shape === 'string') {
    const [kind, rest] = shape.split(':');
    if (kind === 'string') return SUMMARY.slice(0, Number(rest) || 400);
    if (kind === 'integer' || kind === 'number') return 3;
    if (kind === 'boolean') return true;
    if (kind === 'enum') return (rest || '').split('|')[0];
    throw new Error(`ask(): unknown shape "${shape}"`);
  }
  if (Array.isArray(shape)) {
    const [item, n] = Array.isArray(shape[0]) ? shape[0] : [shape[0], 3];
    return Array.from({ length: Math.min(Number(n) || 3, 3) }, () => fill(item));
  }
  if (shape && typeof shape === 'object') return Object.fromEntries(Object.entries(shape).map(([k, v]) => [k.replace(/\?$/, ''), fill(v)]));
  throw new Error('ask(instruction, input, shape) needs a shape, e.g. {"summary": "string:300"}');
}
// store.get/set/remove/keys, within voice_core::live::store's limits.
let storeLeft = 200;
function store(name, args) {
  if (storeLeft-- <= 0) throw new Error('a run can use the store at most 200 times');
  const kept = world.__store || (world.__store = {});
  if (name === 'store_keys') return Object.keys(kept).sort();
  const key = args.key;
  if (typeof key !== 'string' || !/^[a-z0-9_-]{1,40}$/.test(key)) throw new Error(`a store key is 1–40 of a-z, 0-9, _ and - (not "${String(key).slice(0, 60)}")`);
  if (name === 'store_get') return key in kept ? JSON.parse(JSON.stringify(kept[key])) : null;
  if (name === 'store_remove') { delete kept[key]; return undefined; }
  if (args.value === null || args.value === undefined) throw new Error(`store.set("${key}", value) needs a value; store.remove(key) removes one`);
  const size = (v) => Buffer.byteLength(JSON.stringify(v));
  const bytes = size(args.value);
  if (bytes > 32768) throw new Error(`store.set("${key}"): the value is ${bytes} bytes, at most 32768; split it over several keys or keep less of each item`);
  if (!(key in kept) && Object.keys(kept).length >= 64) throw new Error(`store.set("${key}"): the store already has 64 keys; store.remove() the ones no longer needed (store.keys() lists them)`);
  const total = bytes + Object.entries(kept).filter(([k]) => k !== key).reduce((n, [, v]) => n + size(v), 0);
  if (total > 524288) throw new Error(`store.set("${key}"): the store would hold ${total} bytes, at most 524288; store.remove() what is no longer needed (store.keys() lists the keys)`);
  kept[key] = JSON.parse(JSON.stringify(args.value));
  return undefined;
}
function host(name, args) {
  if (name.startsWith('store_')) return store(name, args);
  if (out.calls.length >= 40) throw new Error('too many calls in one run (40)');
  let result;
  switch (name) {
    case 'log': out.logs.push(args.message); return undefined;
    case 'save':
      if (JSON.stringify(args.state).length > 2048) throw new Error('save(state): at most 2 KB');
      out.state = args.state; return undefined;
    case 'again':
      if (!Number.isInteger(args.minutes) || args.minutes < 1 || args.minutes > 1440) throw new Error('again(minutes): 1 to 1440');
      out.again = args.minutes; result = null; break;
    case 'notify': {
      const how = levels.indexOf(args.how);
      if (how < 0) throw new Error('notify(text, how): how is "notice", "chime" or "speak"');
      if (typeof args.text !== 'string' || !args.text.trim() || args.text.length > 200) throw new Error('notify(text): 1 to 200 characters');
      if (how > levels.indexOf(input.attention)) throw new Error(`notify(): this program's attention is "${input.attention}"; set attention to "${args.how}" in live_preview so the user can approve it`);
      if (left <= 0) { result = 'dropped'; break; }
      left -= 1;
      // Silent runs: a test round, and the first run of a program with times of day (Trigger::may_sound).
      const start = input.ctx.trigger === 'start' && input.at_schedule;
      out.notifies.push([start ? 'notice' : args.how, args.text]);
      result = start || input.ctx.trigger === 'preview' ? 'shown' : ['shown', 'chimed', 'spoken'][how];
      break;
    }
    case 'page': case 'json': {
      const host = (/^https?:\/\/([^\/:?#]+)/i.exec(args.url || '') || [])[1];
      if (!host) throw new Error(`${name}(url) needs a URL`);
      if (!(input.fetch_hosts || []).some((h) => h.toLowerCase() === host.toLowerCase())) throw new Error(`${host} isn't in the program's fetch_hosts`);
      const stubbed = stubs && stubFor(stubs[name], args.url);
      if (stubbed) {
        const s = stubs[name][stubbed];
        result = name === 'json' ? s : typeof s === 'string'
          ? { url: args.url, title: '', text: s, links: [], structured: [] }
          : { url: args.url, title: s.title ?? '', text: s.text ?? '', links: s.links ?? [], structured: s.structured ?? [] };
        out.calls.push([name + ' (stub)', args, result]);
        return result;
      }
      // The longest matching prefix, so one item's fixture wins over its API's.
      // (A key "re:…" is a pattern for the whole address, tried first: an API that answers by its query.)
      const keys = Object.keys(input.fixtures);
      const key = keys.find((k) => k.startsWith('re:') && new RegExp(k.slice(3)).test(args.url))
        || keys.filter((k) => args.url.startsWith(k)).sort((a, b) => b.length - a.length)[0];
      if (!key) throw new Error(`${args.url} answered 404 Not Found`);
      result = answer(input.fixtures[key], args.url);
      if (name === 'page') {
        result = result && result.__page
          ? { url: args.url, title: result.__page.title, text: result.__page.text.slice(0, 6000), links: (result.__page.links || []).slice(0, 15), structured: [] }
          : { url: args.url, title: 'Page', text: JSON.stringify(result).slice(0, 6000), links: [], structured: [] };
      } else {
        if (result && result.__page) throw new Error(`${args.url} didn't answer with JSON: expected value at line 1 column 1`);
        const size = JSON.stringify(result).length;
        if (size > 256 * 1024) throw new Error(`${args.url}: the answer is ${Math.round(size / 1024)} KB, more than the 256 KB json() reads`);
      }
      break;
    }
    case 'ask': {
      if (llm <= 0) throw new Error("the program's model budget for this hour is spent (llm_per_hour)");
      llm -= 1;
      out.llm_used += 1;
      result = stubs && stubs.ask != null ? stubs.ask : fill(args.shape);
      out.calls.push([name, { instruction: args.instruction, input: args.input, shape: args.shape }, result]);
      return result;
    }
    case 'grounded':
      if (!Array.isArray(args.items)) throw new Error('grounded(items, source) needs a list of items');
      result = args.items.map(() => true); break;
    case 'tool': {
      if (!stubs) {
        if (!input.tools || !(args.name in input.tools)) throw new Error(input.tools ? `unknown tool "${args.name}"` : 'tool() is not available in this eval');
        result = toolResult(answer(input.tools[args.name], args.args || {}));
        break;
      }
      const s = (stubs.tool || {})[args.name];
      if (s === undefined) throw new Error(`a test doesn't call tools: give its answer in stubs.tool["${args.name}"]`);
      result = toolResult(s);
      out.calls.push(['tool (stub)', args, result]);
      return result;
    }
    case 'agent':
      if (!stubs || stubs.agent == null) throw new Error(stubs ? "a test doesn't run agent(): give its answer in stubs.agent" : 'agent() is not available in this eval');
      out.calls.push(['agent (stub)', args, stubs.agent]);
      return stubs.agent;
    default: throw new Error(`${name}() is not available in this eval`);
  }
  out.calls.push([name, args, result]);
  return result;
}
if (input.direct) {
  let result;
  try { result = toolResult(answer(input.tools[input.direct.tool], input.direct.args || {})); } catch (e) { result = { ok: false, text: String(e), json: null }; }
  console.log(JSON.stringify({ result, world }));
  process.exit(0);
}
try {
  // The run's clock is ctx.now, for a script that reads Date.now() or new Date() as well.
  const now = Date.parse(input.ctx.now) || Date.now();
  class Clock extends Date {
    constructor(...args) { if (args.length) super(...args); else super(now); }
    static now() { return now; }
  }
  const box = vm.createContext({ __host: host, Date: Clock });
  vm.runInContext(input.prelude + '\n' + input.script, box, { timeout: 500 });
  const render = vm.runInContext('typeof render === "function" ? render : null', box);
  if (!render) throw new Error('the script must define function render(ctx, state)');
  const scene = vm.runInContext('(c, s) => JSON.stringify(render(JSON.parse(c), JSON.parse(s)) ?? null)', box)(
    JSON.stringify(input.ctx), JSON.stringify(input.state));
  out.scene = JSON.parse(scene);
} catch (e) {
  out.error = String(e && e.stack ? e.stack.split('\n').slice(0, 3).join(' | ') : e);
}
out.world = world;
console.log(JSON.stringify(out));
