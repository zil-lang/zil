// node rich-features.mjs [/path/to/zil-lsp]
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {dirname, join, relative, resolve} from 'node:path'
import {test} from 'node:test'
import {setTimeout as delay} from 'node:timers/promises'
import {fileURLToPath, pathToFileURL} from 'node:url'
import {withServer} from './lsp-client.mjs'

const defaultExe = resolve(
  dirname(fileURLToPath(import.meta.url)),
  '../../../target/debug/zil-lsp' + (process.platform === 'win32' ? '.exe' : '')
)
const exe = process.argv[2] && !process.argv[2].startsWith('-')
  ? process.argv[2]
  : (process.env.ZIL_LSP_BIN || defaultExe)

const EXPECTED_TOKEN_TYPES = [
  'namespace',
  'type',
  'struct',
  'enum',
  'enumMember',
  'interface',
  'typeParameter',
  'function',
  'method',
  'parameter',
  'variable',
  'property',
  'decorator',
]

const EXPECTED_TOKEN_MODIFIERS = [
  'declaration',
  'readonly',
  'modification',
  'defaultLibrary',
]

async function verify(s, revision, file, status) {
  const job = await s.wait(() => s.jobs.find(j => j.kind === 'verify'
    && j.path === s.path(file) && j.revision === revision), file + ' revision ' + revision)
  assert.equal(job.status, status)
  await s.barrier()
  return job
}

function posOf(text, needle, occurrence = 0, offset = 0) {
  let idx = -1
  for (let i = 0; i <= occurrence; i++) {
    idx = text.indexOf(needle, idx + 1)
    assert(idx >= 0, `needle ${JSON.stringify(needle)} occurrence ${occurrence} not found`)
  }
  const target = idx + offset
  const prefix = text.slice(0, target)
  const lines = prefix.split('\n')
  const line = lines.length - 1
  const last = lines[line].replace(/\r$/, '')
  return {line, character: last.length}
}

function cmpPos(a, b) {
  return a.line !== b.line ? a.line - b.line : a.character - b.character
}

function assertRangeContains(outer, inner, label) {
  assert(
    cmpPos(outer.start, inner.start) <= 0 && cmpPos(inner.end, outer.end) <= 0,
    `${label}: selectionRange ${JSON.stringify(inner)} must be strictly inside range ${JSON.stringify(outer)}`
  )
  assert(
    cmpPos(inner.start, inner.end) <= 0,
    `${label}: selectionRange must be non-reversed`
  )
}

function decodeSemanticTokens(data, text, tokenTypes, tokenModifiers) {
  assert.equal(data.length % 5, 0, 'semantic tokens array length must be multiple of 5')
  const lines = text.split('\n').map(l => l.replace(/\r$/, ''))
  const tokens = []
  let line = 0
  let character = 0
  let prevEndLine = -1
  let prevEndChar = -1
  for (let i = 0; i < data.length; i += 5) {
    const [deltaLine, deltaStart, length, typeIdx, modBits] = data.slice(i, i + 5)
    assert(deltaLine >= 0 && deltaStart >= 0 && length > 0, `invalid token tuple at ${i}`)
    line += deltaLine
    character = deltaLine === 0 ? character + deltaStart : deltaStart
    if (line === prevEndLine) {
      assert(character >= prevEndChar, `overlapping semantic tokens on line ${line}: ${character} < ${prevEndChar}`)
    } else {
      assert(line > prevEndLine, `out-of-order semantic tokens: line ${line} < ${prevEndLine}`)
    }
    prevEndLine = line
    prevEndChar = character + length
    const lineText = lines[line] ?? ''
    const slice = lineText.slice(character, character + length)
    const mods = []
    for (let bit = 0; bit < tokenModifiers.length; bit++) {
      if ((modBits & (1 << bit)) !== 0) mods.push(tokenModifiers[bit])
    }
    tokens.push({
      line,
      character,
      length,
      text: slice,
      type: tokenTypes[typeIdx],
      modifiers: mods,
    })
  }
  return tokens
}

// Direct stdio helper supporting custom initialize capabilities, initializationOptions,
// and arbitrary notifications (such as workspace/didChangeConfiguration).
async function withCustomServer(initialFiles, opts, run) {
  const root = realpathSync.native(mkdtempSync(join(tmpdir(), 'zil rich 中文😀-')))
  const path = file => join(root, file)
  const uri = file => pathToFileURL(path(file)).href
  const jobs = [], queries = [], published = [], logs = [], replies = new Map()
  let id = 0, stderr = '', buffer = Buffer.alloc(0), child, closed, failure
  const guard = f => data => {
    try { f(data) } catch (e) { failure ??= e }
  }
  const send = message => {
    const body = Buffer.from(JSON.stringify({jsonrpc: '2.0', ...message}))
    child.stdin.write(Buffer.concat([Buffer.from('Content-Length: ' + body.length + '\r\n\r\n'), body]))
  }
  const wait = async (pred, label = 'response') => {
    const until = performance.now() + 5000
    for (;;) {
      if (failure) throw failure
      const value = pred()
      if (value) return value
      if (child.exitCode !== null || child.signalCode || performance.now() > until) {
        throw Error('Missing ' + label + ' ' + JSON.stringify({last: jobs.at(-1), log: logs.at(-1)}))
      }
      await delay(2)
    }
  }
  const startRequest = (method, params = null, key = ++id) => {
    replies.delete(key)
    send({id: key, method, params})
    return {
      reply: wait(() => replies.get(key), method),
      cancel: () => send({method: '$/cancelRequest', params: {id: key}}),
    }
  }
  const request = (method, params) => startRequest(method, params).reply
  const notify = (method, params) => send({method, params})
  const barrier = async () => assert.equal((await request('test/barrier')).error.code, -32601)
  const open = (file, text, version = 1) => notify('textDocument/didOpen', {
    textDocument: {uri: uri(file), languageId: 'zil', version, text},
  })
  const change = (file, version, edits) => notify('textDocument/didChange', {
    textDocument: {uri: uri(file), version},
    contentChanges: typeof edits === 'string' ? [{text: edits}] : edits,
  })
  const checkDisk = (files = initialFiles) => {
    assert.deepEqual(readdirSync(root).sort(), Object.keys(files).sort())
    for (const [file, text] of Object.entries(files)) {
      assert.deepEqual(readFileSync(path(file)), Buffer.from(text), file)
    }
  }
  try {
    for (const [file, text] of Object.entries(initialFiles)) {
      writeFileSync(path(file), text, {flag: 'wx'})
    }
    child = spawn(resolve(exe), [], {cwd: root, env: {...process.env, ZIL_LSP_TRACE: '1'}})
    closed = new Promise(res => child.once('close', (code, signal) => res([code, signal])))
    child.on('error', err => { failure ??= err })
    child.stdin.on('error', err => { failure ??= err })
    child.stderr.setEncoding('utf8').on('data', guard(chunk => {
      const lines = (stderr + chunk).split('\n')
      stderr = lines.pop()
      for (const line of lines) {
        const event = JSON.parse(line)
        if (event.query) queries.push(event)
        if (event.kind) jobs.push({...event, at: performance.now()})
      }
    }))
    child.stdout.on('data', guard(chunk => {
      buffer = Buffer.concat([buffer, chunk])
      for (;;) {
        const i = buffer.indexOf('\r\n\r\n')
        if (i < 0) return
        const size = Number(/^Content-Length:\s*(\d+)/im.exec(buffer.subarray(0, i).toString())[1])
        const end = i + 4 + size
        if (buffer.length < end) return
        const msg = JSON.parse(buffer.subarray(i + 4, end))
        buffer = buffer.subarray(end)
        if (msg.method === 'textDocument/publishDiagnostics') {
          const file = relative(root, fileURLToPath(msg.params.uri))
          published.push({...msg.params, file, at: performance.now()})
        } else if (msg.method === 'window/logMessage') logs.push(msg.params.message)
        else if (msg.id !== undefined) {
          assert(!replies.has(msg.id), 'duplicate response for ' + msg.id)
          replies.set(msg.id, msg)
        }
      }
    }))
    const entries = opts.entries ?? []
    let initOptions = opts.initializationOptions ? structuredClone(opts.initializationOptions) : undefined
    if (entries.length) {
      initOptions ??= {}
      initOptions.zil ??= {}
      initOptions.zil.entries = entries.map(uri)
    }
    const init = await request('initialize', {
      rootUri: uri(''),
      workspaceFolders: [{uri: uri(''), name: 'probe'}],
      capabilities: opts.capabilities ?? {},
      initializationOptions: initOptions,
    })
    assert.equal(init.result.capabilities.positionEncoding ?? 'utf-16', 'utf-16')
    notify('initialized', {})
    const result = await run({
      open, change, notify, jobs, queries, published, logs, wait, barrier, uri, path,
      checkDisk, request, startRequest, capabilities: init.result.capabilities,
    })
    assert.equal((await request('shutdown')).result, null)
    notify('exit', null)
    assert.deepEqual(await Promise.race([closed, delay(3000, null, {ref: false})]), [0, null])
    if (failure) throw failure
    assert.equal(buffer.length, 0)
    assert.equal(stderr, '')
    assert(jobs.every(j => j.proverCalls === 0 && j.externalSolvers === 0))
    checkDisk()
    return result
  } finally {
    if (child && child.exitCode === null && !child.signalCode) child.kill('SIGKILL')
    if (closed) await closed
    rmSync(root, {recursive: true, force: true})
  }
}

test('signature help covers direct, cross-file, method, generic, nested, and incomplete calls', async () => {
  const math = [
    'pub struct Scale {',
    '    pub base: i32,',
    '    pub fn apply(self^, factor: i32, offset: i32) -> i32 {',
    '        return self.base * factor + offset;',
    '    }',
    '}',
    'pub fn add(left: i32, right: i32) -> i32 {',
    '    return left + right;',
    '}',
    'pub fn pick<A, B>(first: A, second: B) -> A {',
    '    return first;',
    '}',
    '',
  ].join('\n')

  const main = [
    'import math;',
    'fn inner(a: i32, b: i32) -> i32 { return a + b; }',
    'fn outer(x: i32, y: i32) -> i32 { return x + y; }',
    'pub fn main() -> i32 {',
    '    let s = math.Scale { base: 2 };',
    '    let direct = inner(10, 20);',
    '    let cross = math.add(1, 2);',
    '    let meth = s.apply(3, 4);',
    '    let gen = math.pick(5, true);',
    '    let nested = outer(inner(1, 2), 3);',
    '    return direct + cross + meth + gen + nested;',
    '}',
    '',
  ].join('\n')

  await withServer(exe, {'math.zil': math, 'main.zil': main}, async s => {
    assert.deepEqual(s.capabilities.signatureHelpProvider, {triggerCharacters: ['(', ',']})
    assert.equal(s.capabilities.inlayHintProvider, true)
    assert.equal(s.capabilities.documentSymbolProvider, true)
    assert.equal(s.capabilities.workspaceSymbolProvider, true)
    assert.deepEqual(s.capabilities.semanticTokensProvider, {
      legend: {
        tokenTypes: EXPECTED_TOKEN_TYPES,
        tokenModifiers: EXPECTED_TOKEN_MODIFIERS,
      },
      full: true,
      range: true,
    })
    assert.equal(s.capabilities.codeLensProvider, undefined)
    assert.equal(s.capabilities.executeCommandProvider, undefined)

    s.open('main.zil', main, 1)
    await verify(s, 1, 'main.zil', 'Success')

    const jobsBefore = s.jobs.length
    const queriesBefore = s.queries.length
    const sigAt = (text, needle, occ = 0, offset = 0) => s.request('textDocument/signatureHelp', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(text, needle, occ, offset),
    })

    // Direct call: arg 0 and arg 1
    const direct0 = (await sigAt(main, 'inner(10, 20)', 0, 'inner('.length)).result
    assert.equal(direct0.activeSignature, 0)
    assert.equal(direct0.activeParameter, 0)
    assert.equal(direct0.signatures[0].label, 'fn inner(a: i32, b: i32) -> i32')
    assert.deepEqual(direct0.signatures[0].parameters.map(p => p.label), ['a: i32', 'b: i32'])

    const direct1 = (await sigAt(main, 'inner(10, 20)', 0, 'inner(10, '.length)).result
    assert.equal(direct1.activeParameter, 1)

    // Cross-file module-qualified call
    const cross1 = (await sigAt(main, 'math.add(1, 2)', 0, 'math.add(1, '.length)).result
    assert.equal(cross1.activeParameter, 1)
    assert.equal(cross1.signatures[0].label, 'fn add(left: i32, right: i32) -> i32')
    assert.deepEqual(cross1.signatures[0].parameters.map(p => p.label), ['left: i32', 'right: i32'])

    // Method call omits self from active parameter list
    const meth0 = (await sigAt(main, 's.apply(3, 4)', 0, 's.apply('.length)).result
    assert.equal(meth0.activeParameter, 0)
    assert.deepEqual(meth0.signatures[0].parameters.map(p => p.label), ['factor: i32', 'offset: i32'])
    const meth1 = (await sigAt(main, 's.apply(3, 4)', 0, 's.apply(3, '.length)).result
    assert.equal(meth1.activeParameter, 1)

    // Generic call resolves instantiated parameter types
    const gen1 = (await sigAt(main, 'math.pick(5, true)', 0, 'math.pick(5, '.length)).result
    assert.equal(gen1.activeParameter, 1)
    assert.deepEqual(gen1.signatures[0].parameters.map(p => p.label), ['first: i32', 'second: bool'])

    // Nested call: outer(inner(1, |2), 3) -> inner param 1; outer(inner(1, 2), |3) -> outer param 1
    const nestedInner = (await sigAt(main, 'outer(inner(1, 2), 3)', 0, 'outer(inner(1, '.length)).result
    assert.match(nestedInner.signatures[0].label, /^fn inner\(/)
    assert.equal(nestedInner.activeParameter, 1)

    const nestedOuter = (await sigAt(main, 'outer(inner(1, 2), 3)', 0, 'outer(inner(1, 2), '.length)).result
    assert.match(nestedOuter.signatures[0].label, /^fn outer\(/)
    assert.equal(nestedOuter.activeParameter, 1)

    // Declaration header is NOT a call site
    const declHeader = (await sigAt(main, 'fn outer(x: i32, y: i32)', 0, 'fn outer('.length)).result
    assert.equal(declHeader, null)

    // Zero extra Verify runs during signatureHelp queries
    await s.wait(() => s.queries.length >= queriesBefore + 9, 'signatureHelp query traces')
    assert.equal(s.jobs.length, jobsBefore)
    assert(s.queries.slice(queriesBefore).every(q => q.verificationRequests === 0))

    // Unsaved incomplete call while typing (`math.add(1, `)
    const typing = main.replace('let cross = math.add(1, 2);', 'let cross = math.add(1, ')
    s.change('main.zil', 2, typing)
    const incomplete = (await sigAt(typing, 'math.add(1, ', 0, 'math.add(1, '.length)).result
    assert.ok(incomplete, 'expected signature help for incomplete typing call')
    assert.equal(incomplete.activeParameter, 1)
    assert.equal(incomplete.signatures[0].label, 'fn add(left: i32, right: i32) -> i32')
    assert.deepEqual(incomplete.signatures[0].parameters.map(p => p.label), ['left: i32', 'right: i32'])
  }, ['main.zil'])
})

test('inlay hints emit inferred types and parameter names with suppression, range scoping, and config toggle', async () => {
  const source = [
    'struct Point {',
    '    pub x: i32,',
    '    pub y: i32,',
    '    pub fn scale(self^, factor: i32) -> i32 {',
    '        return self.x * factor;',
    '    }',
    '}',
    'enum Color {',
    '    Red,',
    '    Rgb(i32, i32, i32),',
    '}',
    'fn compute(alpha: i32, beta: i32) -> i32 { return alpha + beta; }',
    'fn make_point() -> Point { return Point { x: 1, y: 2 }; }',
    'pub fn main() -> i32 {',
    '    let explicit: i32 = compute(1, 2);',
    '    let literal = 42;',
    '    let pt_lit = Point { x: 1, y: 2 };',
    '    let color_lit = Color.Red;',
    '    let inferred_sum = compute(10, 20);',
    '    let inferred_pt = make_point();',
    '    let alpha = 5;',
    '    let skipped_param = compute(alpha, 9);',
    '    let scaled = inferred_pt.scale(3);',
    '    return explicit + literal + pt_lit.x + inferred_sum + skipped_param + scaled;',
    '}',
    '',
  ].join('\n')

  await withCustomServer({'main.zil': source}, {entries: ['main.zil']}, async s => {
    s.open('main.zil', source, 1)
    await verify(s, 1, 'main.zil', 'Success')

    const jobsBefore = s.jobs.length
    const queriesBefore = s.queries.length
    const lineOf = needle => posOf(source, needle).line

    // Full range (including past-EOF line 999 to verify viewport range clamping)
    const all = (await s.request('textDocument/inlayHint', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: {line: 0, character: 0}, end: {line: 999, character: 0}},
    })).result

    const typesOn = line => all.filter(h => h.kind === 1 && h.position.line === line)
    const paramsOn = line => all.filter(h => h.kind === 2 && h.position.line === line)

    // Suppressed redundant type hints
    assert.deepEqual(typesOn(lineOf('let explicit: i32')), [], 'explicit type annotation suppressed')
    assert.deepEqual(typesOn(lineOf('let literal = 42')), [], 'scalar literal type suppressed')
    assert.deepEqual(typesOn(lineOf('let pt_lit = Point')), [], 'explicit struct ctor type suppressed')
    assert.deepEqual(typesOn(lineOf('let color_lit = Color.Red')), [], 'enum ctor type suppressed')
    assert.deepEqual(typesOn(lineOf('let alpha = 5')), [], 'scalar literal alpha suppressed')

    // Emitted inferred type hints
    assert.deepEqual(typesOn(lineOf('let inferred_sum')).map(h => h.label), [': i32'])
    assert.deepEqual(
      typesOn(lineOf('let inferred_sum'))[0].position,
      posOf(source, 'inferred_sum', 0, 'inferred_sum'.length)
    )
    assert.deepEqual(typesOn(lineOf('let inferred_pt')).map(h => h.label), [': Point'])
    assert.deepEqual(typesOn(lineOf('let skipped_param')).map(h => h.label), [': i32'])
    assert.deepEqual(typesOn(lineOf('let scaled')).map(h => h.label), [': i32'])

    // Parameter hints + redundant matching identifier & self suppression
    assert.deepEqual(paramsOn(lineOf('let explicit: i32')).map(h => h.label), ['alpha:', 'beta:'])
    assert.deepEqual(paramsOn(lineOf('let inferred_sum')).map(h => h.label), ['alpha:', 'beta:'])
    assert.deepEqual(
      paramsOn(lineOf('let skipped_param')).map(h => h.label),
      ['beta:'],
      'matching identifier arg `alpha` must be suppressed'
    )
    assert.deepEqual(
      paramsOn(lineOf('let scaled')).map(h => h.label),
      ['factor:'],
      'method receiver `self` must be suppressed'
    )

    // Range scoping to a single line
    const ptLine = lineOf('let inferred_pt')
    const scoped = (await s.request('textDocument/inlayHint', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: {line: ptLine, character: 0}, end: {line: ptLine, character: 200}},
    })).result
    assert.equal(scoped.length, 1)
    assert.equal(scoped[0].label, ': Point')
    assert.equal(scoped[0].position.line, ptLine)

    // Toggle types off via workspace/didChangeConfiguration (zero Verify runs!)
    s.notify('workspace/didChangeConfiguration', {
      settings: {zil: {inlayHints: {types: false, parameters: true}}},
    })
    const paramsOnly = (await s.request('textDocument/inlayHint', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: {line: 0, character: 0}, end: {line: 999, character: 0}},
    })).result
    assert(paramsOnly.length > 0 && paramsOnly.every(h => h.kind === 2))

    // Toggle both off
    s.notify('workspace/didChangeConfiguration', {
      settings: {'zil.inlayHints.types': false, 'zil.inlayHints.parameters': false},
    })
    const none = (await s.request('textDocument/inlayHint', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: {line: 0, character: 0}, end: {line: 999, character: 0}},
    })).result
    assert.deepEqual(none, [])

    await s.wait(() => s.queries.length >= queriesBefore + 4, 'inlayHint traces')
    assert.equal(s.jobs.length, jobsBefore, 'didChangeConfiguration + inlayHint must trigger zero Verify jobs')
    assert(s.queries.slice(queriesBefore).every(q => q.verificationRequests === 0))
  })
})

test('documentSymbol returns hierarchical outline with selectionRange inside range and reflects unsaved edits', async () => {
  const source = [
    'const LIMIT: i32 = 10;',
    'type Count = i32;',
    'extern "C" fn ext_noop(n: i32) -> i32;',
    'struct Counter {',
    '    pub value: i32,',
    '    pub fn get(self^) -> i32 {',
    '        return self.value;',
    '    }',
    '}',
    'enum Mode {',
    '    Idle,',
    '    Active(i32),',
    '}',
    'trait Measurable {',
    '    type Output;',
    '    fn measure(self^) -> i32;',
    '}',
    'impl Measurable for Counter {',
    '    type Output = i32;',
    '    fn measure(self^) -> i32 {',
    '        return self.value;',
    '    }',
    '}',
    'impl Counter {',
    '    pub fn bump(self~) -> () {',
    '        self.value = self.value + 1;',
    '    }',
    '}',
    'pub fn main() -> i32 {',
    '    return LIMIT;',
    '}',
    '',
  ].join('\n')

  await withServer(exe, {'main.zil': source}, async s => {
    s.open('main.zil', source, 1)
    await verify(s, 1, 'main.zil', 'Success')

    const jobsBefore = s.jobs.length
    const syms = (await s.request('textDocument/documentSymbol', {
      textDocument: {uri: s.uri('main.zil')},
    })).result

    assert(Array.isArray(syms) && syms.length >= 9)
    const byName = new Map(syms.map(x => [x.name, x]))

    assert.equal(byName.get('LIMIT')?.kind, 14) // Constant
    assert.equal(byName.get('Count')?.kind, 26) // TypeParameter / TypeAlias
    assert.equal(byName.get('ext_noop')?.kind, 12) // Function
    assert.equal(byName.get('main')?.kind, 12) // Function

    const counter = byName.get('Counter')
    assert.equal(counter?.kind, 23) // Struct
    assert.deepEqual(counter.children.map(c => [c.name, c.kind]), [
      ['value', 8], // Field
      ['get', 6],   // Method
    ])

    const mode = byName.get('Mode')
    assert.equal(mode?.kind, 10) // Enum
    assert.deepEqual(mode.children.map(c => [c.name, c.kind]), [
      ['Idle', 22],   // EnumMember
      ['Active', 22], // EnumMember
    ])

    const measurable = byName.get('Measurable')
    assert.equal(measurable?.kind, 11) // Interface
    assert.deepEqual(measurable.children.map(c => [c.name, c.kind]), [
      ['Output', 26],
      ['measure', 6],
    ])

    const traitImpl = byName.get('impl Measurable for Counter')
    assert.ok(traitImpl)
    assert.deepEqual(traitImpl.children.map(c => [c.name, c.kind]), [
      ['Output', 26],
      ['measure', 6],
    ])

    const inhImpl = byName.get('impl Counter')
    assert.ok(inhImpl)
    assert.deepEqual(inhImpl.children.map(c => [c.name, c.kind]), [['bump', 6]])

    // Recursively verify selectionRange is ALWAYS strictly inside range
    const checkTree = nodes => {
      for (const n of nodes) {
        assertRangeContains(n.range, n.selectionRange, n.name)
        if (n.children) checkTree(n.children)
      }
    }
    checkTree(syms)
    assert.equal(s.jobs.length, jobsBefore)

    // Unsaved edit adds a new top-level function immediately visible in documentSymbol
    const edited = source + 'fn unsaved_outline_fn() -> i32 { return 1; }\n'
    s.change('main.zil', 2, edited)
    const updated = (await s.request('textDocument/documentSymbol', {
      textDocument: {uri: s.uri('main.zil')},
    })).result
    assert(updated.some(x => x.name === 'unsaved_outline_fn' && x.kind === 12))
    checkTree(updated)
  }, ['main.zil'])
})

test('workspace/symbol ranks exact, prefix, and substring matches across entries with deduplication', async () => {
  const shared = [
    'pub struct Alpha {',
    '    pub x: i32,',
    '}',
    'pub fn alpha() -> i32 { return 1; }',
    'pub fn alpha_helper() -> i32 { return 2; }',
    'pub fn my_alpha_fn() -> i32 { return 3; }',
    '',
  ].join('\n')
  const entryA = [
    'import shared;',
    'pub fn entry_a_only() -> i32 {',
    '    let a = shared.Alpha { x: shared.alpha() };',
    '    return a.x;',
    '}',
    '',
  ].join('\n')
  const entryB = [
    'import shared;',
    'pub fn entry_b_only() -> i32 {',
    '    return shared.alpha_helper() + shared.my_alpha_fn();',
    '}',
    '',
  ].join('\n')

  await withServer(exe, {'shared.zil': shared, 'entry_a.zil': entryA, 'entry_b.zil': entryB}, async s => {
    s.open('shared.zil', shared, 1)
    await verify(s, 1, 'entry_a.zil', 'Success')
    await verify(s, 1, 'entry_b.zil', 'Success')

    const jobsBefore = s.jobs.length
    const queriesBefore = s.queries.length

    // Exact > prefix > substring ranking + deduplication of shared.zil across both entries
    const alphaHits = (await s.request('workspace/symbol', {query: 'alpha'})).result
    const names = alphaHits.map(x => x.name)
    assert.deepEqual(names, ['alpha', 'Alpha', 'alpha_helper', 'my_alpha_fn'])
    assert(alphaHits.every(x => x.location.uri === s.uri('shared.zil')))

    // Cross-entry search finds symbols from both entry_a and entry_b
    const entryHits = (await s.request('workspace/symbol', {query: 'entry_'})).result
    assert.deepEqual(entryHits.map(x => x.name), ['entry_a_only', 'entry_b_only'])
    assert.equal(entryHits[0].location.uri, s.uri('entry_a.zil'))
    assert.equal(entryHits[1].location.uri, s.uri('entry_b.zil'))

    // Empty query returns bounded deterministic top-level workspace symbols
    const empty1 = (await s.request('workspace/symbol', {query: ''})).result
    const empty2 = (await s.request('workspace/symbol', {query: ''})).result
    assert(empty1.length >= 6 && empty1.length <= 100)
    assert.deepEqual(empty1, empty2)

    await s.wait(() => s.queries.length >= queriesBefore + 4, 'workspace/symbol traces')
    assert.equal(s.jobs.length, jobsBefore)
    assert(s.queries.slice(queriesBefore).every(q => q.verificationRequests === 0))

    // Unsaved buffer edit immediately visible in workspace/symbol
    const editedShared = shared + 'pub fn zebra_live() -> i32 { return 9; }\n'
    s.change('shared.zil', 2, editedShared)
    const zebra = (await s.request('workspace/symbol', {query: 'zebra'})).result
    assert.deepEqual(zebra.map(x => x.name), ['zebra_live'])
    assert.equal(zebra[0].location.uri, s.uri('shared.zil'))
  }, ['entry_a.zil', 'entry_b.zil'])
})

test('semanticTokens full and range emit UTF-16 delta tokens with domain and mutability modifiers', async () => {
  const source = [
    '/*中😀*/ struct Item {',
    '    pub val: i32,',
    '}',
    'fn read_dom<@D>(shared: i32^) -> i32 with @D^ {',
    '    return shared.*;',
    '}',
    'fn write_dom<@D>(excl: i32~) -> () with @D~ {',
    '    excl.* = 1;',
    '}',
    'pub fn main() -> i32 {',
    '    /*中😀*/ let imm: i32 = 10;',
    '    /*中😀*/ var mut_v: i32 = 20;',
    '    let item = Item { val: imm + mut_v };',
    '    return item.val;',
    '}',
    '',
  ].join('\n')

  await withServer(exe, {'main.zil': source}, async s => {
    s.open('main.zil', source, 1)
    await verify(s, 1, 'main.zil', 'Success')

    const jobsBefore = s.jobs.length
    const queriesBefore = s.queries.length
    const legend = s.capabilities.semanticTokensProvider.legend

    const full = (await s.request('textDocument/semanticTokens/full', {
      textDocument: {uri: s.uri('main.zil')},
    })).result
    assert(Array.isArray(full.data) && full.data.length > 0)

    const tokens = decodeSemanticTokens(full.data, source, legend.tokenTypes, legend.tokenModifiers)
    const findTok = (text, line = undefined) => tokens.find(t => t.text === text && (line === undefined || t.line === line))

    // UTF-16 CJK + emoji position accuracy on lines with /*中😀*/
    const itemDecl = findTok('Item', 0)
    assert.ok(itemDecl, 'expected Item struct declaration token')
    assert.equal(itemDecl.type, 'struct')
    assert(itemDecl.modifiers.includes('declaration'))
    assert.equal(itemDecl.character, posOf(source, 'Item').character)

    const valField = findTok('val', 1)
    assert.ok(valField, 'expected val property token')
    assert.equal(valField.type, 'property')
    assert(valField.modifiers.includes('declaration'))

    // @Domain generic declaration & with @D^ / with @D~ permission contracts
    const domDecl = findTok('@D', 3)
    assert.ok(domDecl, 'expected @D generic scope decorator token')
    assert.equal(domDecl.type, 'decorator')
    assert(domDecl.modifiers.includes('declaration'))

    const readContract = findTok('@D^', 3)
    assert.ok(readContract, 'expected @D^ read contract decorator token')
    assert.equal(readContract.type, 'decorator')
    assert(readContract.modifiers.includes('readonly'))

    const writeContract = findTok('@D~', 6)
    assert.ok(writeContract, 'expected @D~ write contract decorator token')
    assert.equal(writeContract.type, 'decorator')
    assert(writeContract.modifiers.includes('modification'))

    // Shared (^) vs exclusive (~) parameters
    const sharedParam = findTok('shared', 3)
    assert.equal(sharedParam?.type, 'parameter')
    assert(sharedParam.modifiers.includes('readonly'))

    const exclParam = findTok('excl', 6)
    assert.equal(exclParam?.type, 'parameter')
    assert(exclParam.modifiers.includes('modification'))

    // Immutable (`let`) vs mutable (`var`) locals after UTF-16 CJK+emoji prefix
    const immLocal = findTok('imm', 10)
    assert.equal(immLocal?.type, 'variable')
    assert(immLocal.modifiers.includes('declaration'))
    assert(immLocal.modifiers.includes('readonly'))
    assert.equal(immLocal.character, posOf(source, 'imm').character)

    const mutLocal = findTok('mut_v', 11)
    assert.equal(mutLocal?.type, 'variable')
    assert(mutLocal.modifiers.includes('declaration'))
    assert(mutLocal.modifiers.includes('modification'))
    assert.equal(mutLocal.character, posOf(source, 'mut_v').character)

    // Function declaration token
    const mainDecl = findTok('main', 9)
    assert.equal(mainDecl?.type, 'function')
    assert(mainDecl.modifiers.includes('declaration'))

    // /range restricted to lines 9..14 (`main` function only)
    const rangeRes = (await s.request('textDocument/semanticTokens/range', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: {line: 9, character: 0}, end: {line: 14, character: 1}},
    })).result
    const ranged = decodeSemanticTokens(rangeRes.data, source, legend.tokenTypes, legend.tokenModifiers)
    assert(ranged.length > 0)
    assert(ranged.every(t => t.line >= 9 && t.line <= 14))
    assert.deepEqual(
      ranged,
      tokens.filter(t => t.line >= 9 && t.line <= 14),
      'semanticTokens/range must match exact subset of /full in the requested range'
    )

    await s.wait(() => s.queries.length >= queriesBefore + 2, 'semanticTokens traces')
    assert.equal(s.jobs.length, jobsBefore)
    assert(s.queries.slice(queriesBefore).every(q => q.verificationRequests === 0))
  }, ['main.zil'])
})

test('client capability negotiation, minimal client graceful degradation, and cancellation', async () => {
  const source = [
    'struct Pair {',
    '    pub left: i32,',
    '    pub right: i32,',
    '}',
    'fn combine(first: i32, second: i32) -> i32 { return first + second; }',
    'pub fn main() -> i32 {',
    '    let out = combine(10, 20);',
    '    return out;',
    '}',
    '',
  ].join('\n')

  // Case A: labelOffsetSupport=true, hierarchicalDocumentSymbolSupport=false, initializationOptions inlayHints
  await withCustomServer(
    {'main.zil': source},
    {
      entries: ['main.zil'],
      capabilities: {
        textDocument: {
          signatureHelp: {
            signatureInformation: {
              parameterInformation: {labelOffsetSupport: true},
            },
          },
          documentSymbol: {
            hierarchicalDocumentSymbolSupport: false,
          },
        },
      },
      initializationOptions: {
        zil: {inlayHints: {types: false, parameters: true}},
      },
    },
    async s => {
      s.open('main.zil', source, 1)
      await verify(s, 1, 'main.zil', 'Success')

      const sh = (await s.request('textDocument/signatureHelp', {
        textDocument: {uri: s.uri('main.zil')},
        position: posOf(source, 'combine(10, 20)', 0, 'combine(10, '.length),
      })).result
      assert.equal(sh.activeParameter, 1)
      const label = sh.signatures[0].label
      const offsets = sh.signatures[0].parameters.map(p => p.label)
      assert(offsets.every(o => Array.isArray(o) && o.length === 2))
      assert.equal(label.slice(offsets[0][0], offsets[0][1]), 'first: i32')
      assert.equal(label.slice(offsets[1][0], offsets[1][1]), 'second: i32')

      // Flat SymbolInformation fallback when client requests non-hierarchical documentSymbol
      const flat = (await s.request('textDocument/documentSymbol', {
        textDocument: {uri: s.uri('main.zil')},
      })).result
      assert(flat.some(x => x.name === 'Pair' && x.location && !x.selectionRange))
      assert(flat.some(x => x.name === 'left' && x.containerName === 'Pair' && x.location))

      // initializationOptions honored for inlayHints (types disabled, parameters enabled)
      const hints = (await s.request('textDocument/inlayHint', {
        textDocument: {uri: s.uri('main.zil')},
        range: {start: {line: 0, character: 0}, end: {line: 99, character: 0}},
      })).result
      assert(hints.length === 2 && hints.every(h => h.kind === 2))
    }
  )

  // Case B: Minimal client with empty capabilities {} + $/cancelRequest handling
  await withCustomServer({'main.zil': source}, {capabilities: {}}, async s => {
    s.open('main.zil', source, 1)
    await verify(s, 1, 'main.zil', 'Success')

    const sh = (await s.request('textDocument/signatureHelp', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(source, 'combine(10, 20)', 0, 'combine('.length),
    })).result
    assert.equal(sh.activeParameter, 0)
    assert.equal(sh.signatures[0].parameters[0].label, 'first: i32')

    const ws = (await s.request('workspace/symbol', {query: 'combine'})).result
    assert.deepEqual(ws.map(x => x.name), ['combine'])

    // Immediately cancel a new request after an unsaved edit invalidates cached snapshots
    s.change('main.zil', 2, source + 'fn extra_cancel_test() -> i32 { return 7; }\n')
    const req = s.startRequest('textDocument/semanticTokens/full', {
      textDocument: {uri: s.uri('main.zil')},
    })
    req.cancel()
    const reply = await req.reply
    assert(
      reply.error?.code === -32800 || Array.isArray(reply.result?.data),
      'cancelled request must either return RequestCanceled (-32800) or complete cleanly'
    )
  })
})

function applyTextEdits(text, edits) {
  const lines = text.split('\n')
  const lineStarts = []
  let off = 0
  for (const line of lines) {
    lineStarts.push(off)
    off += line.length + 1
  }
  const toOffset = pos => lineStarts[pos.line] + pos.character
  const sorted = [...edits].sort((a, b) => toOffset(b.range.start) - toOffset(a.range.start))
  let out = text
  for (const e of sorted) {
    const start = toOffset(e.range.start)
    const end = toOffset(e.range.end)
    out = out.slice(0, start) + e.newText + out.slice(end)
  }
  return out
}

test('multi-error unsaved workflow combines verified quick fixes, assist skeletons, and live re-verification', async () => {
  const helper = 'pub fn read(x: i32^) -> i32 { return x.*; }\n'
  const mainBroken = [
    'import helper;',
    'struct Point { x: i32, y: i32, z: i32 }',
    'enum Color { Red, Green, Blue }',
    'fn pick(c: Color) -> i32 {',
    '    return c match {',
    '        Color.Red => 1,',
    '    };',
    '}',
    'pub fn main() -> i32 {',
    '    let v: i32 = 41;',
    '    let p = Point { x: helper.read(v) };',
    '    return p.x + pick(Color.Red);',
    '}',
    '',
  ].join('\n')

  const latestDiags = (s, file) => s.published.filter(p => p.file === file).at(-1)?.diagnostics || []

  await withServer(exe, {'helper.zil': helper, 'main.zil': mainBroken}, async s => {
    s.open('main.zil', mainBroken, 1)
    await verify(s, 1, 'main.zil', 'SafeReject')
    await s.wait(
      () => latestDiags(s, 'main.zil').length >= 2,
      'initial multi-error diagnostics'
    )

    // 1. Verified shared borrow fix `helper.read(v)` -> `v^` stays NeedsConfirmation (never promoted)
    //    AND published diagnostic.data.details carries structured reason/types/suggestions!
    const diagsRev1 = latestDiags(s, 'main.zil')
    const borrowDiag = diagsRev1.find(d => d.code === 'E-TYPE-MISMATCH')
    assert(borrowDiag?.data?.details, `expected structured details in diagnostic.data: ${JSON.stringify(borrowDiag)}`)
    assert.equal(borrowDiag.data.details.reason, 'missing_shared_borrow')
    assert.equal(borrowDiag.data.details.expected_type, 'i32^')
    assert.equal(borrowDiag.data.details.found_type, 'i32')
    assert(
      borrowDiag.data.details.suggestions.some(sg => sg.id === 'insert-shared-borrow' && sg.applicability === 'needs_confirmation'),
      `expected structured suggestion in diagnostic.data.details: ${JSON.stringify(borrowDiag.data.details)}`
    )
    const missingFieldDiag = diagsRev1.find(d => d.code === 'E-RECORD-MISSING-FIELD')
    assert.deepEqual(missingFieldDiag?.data?.details?.missing_items, ['y', 'z'])

    const borrowPos = posOf(mainBroken, 'helper.read(v)', 0, 'helper.read('.length)
    const borrowActions = (await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: borrowPos, end: {line: borrowPos.line, character: borrowPos.character + 1}},
      context: {diagnostics: diagsRev1},
    })).result
    const borrowFix = borrowActions.find(a => !a.isPreferred && a.title.includes('v^'))
    assert(borrowFix, `expected NeedsConfirmation v^ quick fix, got ${JSON.stringify(borrowActions)}`)
    assert.equal(borrowFix.kind, 'quickfix')
    assert.equal(borrowFix.data?.applicability, 'needs_confirmation')

    // 2. AssistSkeleton for missing struct fields `y, z` (not preferred, kind quickfix.assist)
    const pointPos = posOf(mainBroken, 'Point { x: helper.read(v) }')
    const pointActions = (await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: pointPos, end: {line: pointPos.line, character: pointPos.character + 5}},
      context: {diagnostics: diagsRev1},
    })).result
    const pointSkel = pointActions.find(a => !a.isPreferred && a.title.includes('Fill missing struct fields'))
    assert(pointSkel, `expected struct skeleton action, got ${JSON.stringify(pointActions)}`)
    assert.equal(pointSkel.kind, 'quickfix.assist')
    assert.equal(pointSkel.data?.applicability, 'assist_skeleton')

    // Apply borrow fix to the unsaved buffer
    const uri = s.uri('main.zil')
    const editsFor = (action, targetUri) => {
      if (action.edit?.changes?.[targetUri]) return action.edit.changes[targetUri]
      const docEdit = (action.edit?.documentChanges || []).find(
        dc => dc.textDocument?.uri === targetUri
      )
      assert(docEdit, `expected edits for ${targetUri} in ${JSON.stringify(action.edit)}`)
      return docEdit.edits
    }
    let cur = applyTextEdits(mainBroken, editsFor(borrowFix, uri))
    s.change('main.zil', 2, cur)
    await verify(s, 2, 'main.zil', 'SafeReject')
    await s.wait(
      () => s.published.some(p => p.file === 'main.zil' && p.version === 2 && p.diagnostics.length >= 1),
      'rev 2 published diagnostics'
    )

    // Apply refreshed struct field skeleton and replace TODO placeholders
    const pointActions2 = (await s.request('textDocument/codeAction', {
      textDocument: {uri},
      range: {start: posOf(cur, 'Point { x: helper'), end: posOf(cur, 'Point { x: helper', 0, 5)},
      context: {diagnostics: latestDiags(s, 'main.zil')},
    })).result
    const pointSkel2 = pointActions2.find(a => !a.isPreferred && a.title.includes('Fill missing struct fields'))
    assert(pointSkel2, `expected refreshed struct skeleton, got ${JSON.stringify(pointActions2)}`)
    cur = applyTextEdits(cur, editsFor(pointSkel2, uri)).replaceAll('/* TODO */', '0')

    // 3. Once type inference succeeds, MIR lowering reports non-exhaustive match with concrete arms
    s.change('main.zil', 3, cur)
    await verify(s, 3, 'main.zil', 'SafeReject')
    await s.wait(
      () => s.published.some(
        p => p.file === 'main.zil' && p.version === 3 && p.diagnostics.some(d => d.code === 'E-MATCH-NONEXHAUSTIVE')
      ),
      'non-exhaustive match diagnostic'
    )
    const matchDiag3 = latestDiags(s, 'main.zil').find(d => d.code === 'E-MATCH-NONEXHAUSTIVE')
    assert.deepEqual(matchDiag3?.data?.details?.missing_items, ['Color.Green', 'Color.Blue'])
    assert.equal(matchDiag3?.data?.details?.origin, 'root_cause')

    const matchActions3 = (await s.request('textDocument/codeAction', {
      textDocument: {uri},
      range: {start: posOf(cur, 'c match'), end: posOf(cur, 'c match', 0, 7)},
      context: {diagnostics: latestDiags(s, 'main.zil')},
    })).result
    const matchSkel3 = matchActions3.find(a => !a.isPreferred && a.title.includes('Add missing match arms'))
    assert(matchSkel3, `expected refreshed match skeleton, got ${JSON.stringify(matchActions3)}`)
    assert.equal(matchSkel3.kind, 'quickfix.assist')
    assert.equal(matchSkel3.data?.applicability, 'assist_skeleton')
    const skelApplied = applyTextEdits(cur, editsFor(matchSkel3, uri))
    assert(!skelApplied.includes('_ =>'), 'skeleton must never emit `_ =>` catch-all')
    cur = skelApplied.replaceAll('/* TODO */', '2')

    s.change('main.zil', 4, cur)
    await verify(s, 4, 'main.zil', 'Success')
    await s.wait(
      () => s.published.some(p => p.file === 'main.zil' && p.version === 4 && p.diagnostics.length === 0),
      'all diagnostics cleared'
    )

    // Rich LSP queries work cleanly on the recovered unsaved buffer with 0 extra Verify runs
    const jobsBefore = s.jobs.length
    const syms = (await s.request('textDocument/documentSymbol', {textDocument: {uri}})).result
    assert(syms.some(x => x.name === 'Point') && syms.some(x => x.name === 'Color'))
    const hints = (await s.request('textDocument/inlayHint', {
      textDocument: {uri},
      range: {start: {line: 0, character: 0}, end: {line: 40, character: 0}},
    })).result
    assert(hints.some(h => h.label === 'x:' && h.kind === 2), `expected parameter hint x:, got ${JSON.stringify(hints)}`)
    assert(hints.some(h => h.label === 'c:' && h.kind === 2), `expected parameter hint c:, got ${JSON.stringify(hints)}`)
    assert(!hints.some(h => h.label === ': Point'), 'redundant type hint on obvious Point literal should be suppressed')
    assert.equal(s.jobs.length, jobsBefore, 'rich queries must trigger zero extra Verify runs')
  }, ['main.zil'])
})

test('LSP diagnostic.data.details, codeAction applicability tiers, generic trait skeleton, and independent identical errors', async () => {
  const helper = 'pub fn ok() -> i32 { return 1; }\n'
  const traitBroken = [
    'trait Codec<T> {',
    '    fn encode(self^, value: T) -> i32;',
    '    fn decode(self^, raw: i32) -> T;',
    '}',
    'struct Num {}',
    'impl Codec<i32> for Num {}',
    'pub fn main() -> i32 { return 0; }',
    '',
  ].join('\n')

  const bodyErrors = [
    'fn read(x: i32^) -> i32 { return x.*; }',
    'enum Fail { Bad }',
    'fn fallible() -> i32 ! Fail { return 1; }',
    'fn run_try() -> i32 ! Fail {',
    '    let v: i32 = fallible();',
    '    return v;',
    '}',
    'pub fn main() -> i32 {',
    '    let a: i32 = 1;',
    '    let b: i32 = 2;',
    '    let x = read(a);',
    '    let y = read(b);',
    '    return x + y;',
    '}',
    '',
  ].join('\n')

  const missingImportSrc = [
    'pub fn main() -> i32 {',
    '    return helper.ok();',
    '}',
    '',
  ].join('\n')

  const latestDiags = (s, file) => s.published.filter(p => p.file === file).at(-1)?.diagnostics || []
  const editsFor = (action, targetUri) => {
    const docEdit = (action.edit?.documentChanges || []).find(dc => dc.textDocument?.uri === targetUri)
    assert(docEdit, `expected edits for ${targetUri} in ${JSON.stringify(action.edit)}`)
    return docEdit.edits
  }

  await withServer(exe, {'helper.zil': helper, 'main.zil': traitBroken}, async s => {
    const uri = s.uri('main.zil')
    s.open('main.zil', traitBroken, 1)
    await verify(s, 1, 'main.zil', 'SafeReject')
    await s.wait(() => latestDiags(s, 'main.zil').length >= 1, 'trait diagnostic')

    const diags1 = latestDiags(s, 'main.zil')
    const traitDiag = diags1.find(d => d.data?.details?.reason === 'missing_trait_methods')
    assert(traitDiag, `expected missing_trait_methods in diagnostic.data.details: ${JSON.stringify(diags1)}`)
    assert.deepEqual(traitDiag.data.details.missing_items, ['encode', 'decode'])
    assert.equal(traitDiag.data.details.origin, 'root_cause')

    // 1. Instantiated generic trait skeleton (`assist_skeleton`, `quickfix.assist`, NO unbound `T`)
    const implPos = posOf(traitBroken, 'impl Codec<i32>')
    const implActions = (await s.request('textDocument/codeAction', {
      textDocument: {uri},
      range: {start: implPos, end: {line: implPos.line, character: implPos.character + 15}},
      context: {diagnostics: diags1},
    })).result
    const implSkel = implActions.find(a => a.title.includes('Implement missing trait methods'))
    assert(implSkel, `expected generic trait skeleton, got ${JSON.stringify(implActions)}`)
    assert.equal(implSkel.kind, 'quickfix.assist')
    assert.equal(implSkel.isPreferred, false)
    assert.equal(implSkel.data?.applicability, 'assist_skeleton')
    const traitEdits = editsFor(implSkel, uri)
    const patchedTrait = applyTextEdits(traitBroken, traitEdits)
    assert(patchedTrait.includes('fn encode(self^, value: i32) -> i32'), patchedTrait)
    assert(patchedTrait.includes('fn decode(self^, raw: i32) -> i32'), patchedTrait)
    assert(
      traitEdits.every(e => !e.newText.includes('value: T') && !e.newText.includes('-> T')),
      JSON.stringify(traitEdits)
    )
    const filledTrait = patchedTrait
      .replace('/* TODO */', 'return value;')
      .replace('/* TODO */', 'return raw;')
    s.change('main.zil', 2, filledTrait)
    await verify(s, 2, 'main.zil', 'Success')

    // 2. Body-level `!` propagation & two identical `read(a)` / `read(b)` errors
    s.change('main.zil', 3, bodyErrors)
    await verify(s, 3, 'main.zil', 'SafeReject')
    await s.wait(
      () => s.published.some(p => p.file === 'main.zil' && p.version === 3 && p.diagnostics.length >= 3),
      'rev 3 body diagnostics'
    )
    const diags3 = latestDiags(s, 'main.zil')

    // `!` propagation stays `needs_confirmation` (NEVER promoted to `machine_applicable`)
    const tryPos = posOf(bodyErrors, 'fallible();')
    const tryActions = (await s.request('textDocument/codeAction', {
      textDocument: {uri},
      range: {start: tryPos, end: {line: tryPos.line, character: tryPos.character + 10}},
      context: {diagnostics: diags3},
    })).result
    const tryFix = tryActions.find(a => a.title.includes('!'))
    assert(tryFix, `expected ! propagation action, got ${JSON.stringify(tryActions)}`)
    assert.equal(tryFix.kind, 'quickfix')
    assert.equal(tryFix.isPreferred, false)
    assert.equal(tryFix.data?.applicability, 'needs_confirmation')

    // Two identical `read(a)` and `read(b)` errors BOTH independently return fixes
    const posA = posOf(bodyErrors, 'read(a)', 0, 5)
    const actsA = (await s.request('textDocument/codeAction', {
      textDocument: {uri},
      range: {start: posA, end: {line: posA.line, character: posA.character + 1}},
      context: {diagnostics: diags3},
    })).result
    assert(
      actsA.some(a => a.title.includes('a^') && a.data?.applicability === 'needs_confirmation' && !a.isPreferred),
      `expected independent a^ fix, got ${JSON.stringify(actsA)}`
    )
    const posB = posOf(bodyErrors, 'read(b)', 0, 5)
    const actsB = (await s.request('textDocument/codeAction', {
      textDocument: {uri},
      range: {start: posB, end: {line: posB.line, character: posB.character + 1}},
      context: {diagnostics: diags3},
    })).result
    assert(
      actsB.some(a => a.title.includes('b^') && a.data?.applicability === 'needs_confirmation' && !a.isPreferred),
      `expected independent b^ fix, got ${JSON.stringify(actsB)}`
    )

    // 3. Deterministic `machine_applicable` fix (`import helper;`) delivers `isPreferred: true`
    s.change('main.zil', 4, missingImportSrc)
    await verify(s, 4, 'main.zil', 'SafeReject')
    const impPos = posOf(missingImportSrc, 'helper')
    const impActions = (await s.request('textDocument/codeAction', {
      textDocument: {uri},
      range: {start: impPos, end: {line: impPos.line, character: impPos.character + 6}},
      context: {diagnostics: latestDiags(s, 'main.zil')},
    })).result
    const impFix = impActions.find(a => a.title.includes('import helper;'))
    assert(impFix, `expected import quick fix, got ${JSON.stringify(impActions)}`)
    assert.equal(impFix.kind, 'quickfix')
    assert.equal(impFix.isPreferred, true)
    assert.equal(impFix.data?.applicability, 'machine_applicable')
  }, ['main.zil'])
})
