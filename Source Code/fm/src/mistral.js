// Le Chat's own calls, run inside its page by the hidden browser (src/mistral.rs puts the prompt in place of
// __PROMPT__). A new chat each time: POST /api/chat (mode "create") streams back lines "<n>:<json>" whose
// {"json": {"type": "message", "patches": [...]}} patch the assistant message (replace / add / append / remove at
// a JSON pointer); the answer is the text of its contentChunks. Then the chat is deleted again (tRPC chat.delete),
// so the user's chat list stays clean. Returns {text} or {error, status}.
const prompt = __PROMPT__;
if (!/^https:\/\/chat\.mistral\.ai\//.test(location.href)) return { error: 'signin', where: location.host };
const trpcHeaders = { 'content-type': 'application/json', 'trpc-accept': 'application/jsonl', 'x-trpc-source': 'nextjs-react' };
let modelConfig;
try {
  const input = encodeURIComponent(JSON.stringify({ 0: { json: { productType: 'work' } } }));
  const r = await fetch('/api/trpc/chat.getNewChatConfig?batch=1&input=' + input, { headers: { 'x-trpc-source': 'nextjs-react' } });
  if (r.headers.get('cf-mitigated')) return { error: 'challenge', status: r.status };
  if (r.status === 401 || r.status === 403) return { error: 'signin', status: r.status };
  const v = JSON.parse(await r.text());
  modelConfig = v[0].result.data.json.modelConfig || undefined;
} catch (e) {}
const id = crypto.randomUUID();
const off = -new Date().getTimezoneOffset();
const tz = 'T' + (off < 0 ? '-' : '+') + String(Math.floor(Math.abs(off) / 60)).padStart(2, '0') + ':' + String(Math.abs(off) % 60).padStart(2, '0') + ' (' + Intl.DateTimeFormat().resolvedOptions().timeZone + ')';
const d = new Date();
const body = {
  content: [{ type: 'text', text: prompt }], transcriptionsMetadata: [], incognito: false, files: [], uploadTargetChatId: id,
  features: [], integrations: [], libraries: [], reviewComments: [], mode: 'create', productType: 'work',
  clientPromptData: { currentDate: d.getFullYear() + '-' + String(d.getMonth() + 1).padStart(2, '0') + '-' + String(d.getDate()).padStart(2, '0'), userTimezone: tz },
  disabledFeatures: [], supportedTaskCallbacks: [],
};
if (modelConfig) body.modelConfig = modelConfig;
const drop = async () => {
  try { await fetch('/api/trpc/chat.delete?batch=1', { method: 'POST', headers: trpcHeaders, body: JSON.stringify({ 0: { json: { id } } }) }); } catch (e) {}
};
const ptr = (p) => (p === '' || p === '/' ? [] : p.replace(/^\//, '').split('/').map((s) => s.replace(/~1/g, '/').replace(/~0/g, '~')));
const apply = (root, ops) => {
  for (const op of ops) {
    const keys = ptr(op.path || '');
    if (!keys.length) { if (op.op === 'replace' || op.op === 'add') root = op.value; else if (op.op === 'append') root = (root || '') + op.value; continue; }
    let o = root;
    for (const k of keys.slice(0, -1)) { if (o[k] === undefined || o[k] === null) o[k] = /^\d+$/.test(k) ? [] : {}; o = o[k]; }
    const k = keys[keys.length - 1];
    if (op.op === 'append') o[k] = (o[k] || '') + op.value;
    else if (op.op === 'remove') { if (Array.isArray(o)) o.splice(+k, 1); else delete o[k]; }
    else if (op.op === 'add' && Array.isArray(o)) { if (k === '-') o.push(op.value); else o.splice(+k, 0, op.value); }
    else o[k] = op.value;
  }
  return root;
};
let r;
try {
  r = await fetch('/api/chat', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
} catch (e) {
  return { error: 'network', detail: String(e) };
}
if (r.headers.get('cf-mitigated')) return { error: 'challenge', status: r.status };
if (r.status === 401 || r.status === 403) { await drop(); return { error: 'signin', status: r.status }; }
if (r.status !== 200) { let t = ''; try { t = (await r.text()).slice(0, 300); } catch (e) {} await drop(); return { error: 'status', status: r.status, detail: t }; }
const msgs = {};
let answerId = null, status = null, failure = null, lines = 0;
const reader = r.body.getReader();
const dec = new TextDecoder();
let buf = '';
const take = (line) => {
  const m = /^\d+:(.*)$/.exec(line);
  if (!m) return;
  let v;
  try { v = JSON.parse(m[1]); } catch (e) { return; }
  lines++;
  const e = v && v.json;
  if (!e) return;
  if (e.type === 'message' && e.messageId && Array.isArray(e.patches)) {
    msgs[e.messageId] = apply(msgs[e.messageId] || {}, e.patches);
    const mm = msgs[e.messageId];
    if (mm && mm.role === 'assistant') { answerId = e.messageId; if (mm.generationStatus) status = mm.generationStatus; }
  } else if (e.type === 'error' || e.error) {
    failure = JSON.stringify(e).slice(0, 300);
  }
};
try {
  for (;;) {
    const { done, value } = await reader.read();
    if (value) buf += dec.decode(value, { stream: true });
    let i;
    while ((i = buf.indexOf('\n')) >= 0) { take(buf.slice(0, i)); buf = buf.slice(i + 1); }
    if (done) { if (buf) take(buf); break; }
    if (status && /^(success|error|failed|failure|cancell?ed|aborted|stopped|blocked)$/.test(status)) break;
  }
} catch (e) {
  failure = failure || String(e);
}
try { reader.cancel(); } catch (e) {}
await drop();
const a = answerId && msgs[answerId];
let text = '';
if (a) {
  if (Array.isArray(a.contentChunks)) text = a.contentChunks.filter((c) => c && c.type === 'text' && typeof c.text === 'string').map((c) => c.text).join('');
  if (!text && typeof a.content === 'string') text = a.content;
}
if (!text) return { error: 'empty', generation: status, detail: failure, lines };
return { text, generation: status, lines };
