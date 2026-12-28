// node refactor.mjs /path/to/zil-lsp
import assert from 'node:assert/strict'
import {test} from 'node:test'
import {withServer} from './lsp-client.mjs'

const exe = process.argv[2]

async function verify(s, revision, file, status) {
  const job = await s.wait(() => s.jobs.find(j => j.kind === 'verify'
    && j.path === s.path(file) && j.revision === revision), file + ' revision ' + revision)
  assert.equal(job.status, status)
  await s.barrier()
  return job
}

function posOf(text, needle, occurrence = 0) {
  let idx = -1
  for (let i = 0; i <= occurrence; i++) {
    idx = text.indexOf(needle, idx + 1)
    assert(idx >= 0, `needle ${JSON.stringify(needle)} occurrence ${occurrence} not found`)
  }
  const prefix = text.slice(0, idx)
  const lines = prefix.split('\n')
  const line = lines.length - 1
  const last = lines[line].replace(/\r$/, '')
  return {line, character: last.length}
}

function applyTextEdits(text, edits) {
  const lines = text.split('\n')
  const lineOffsets = []
  let off = 0
  for (const l of lines) {
    lineOffsets.push(off)
    off += l.length + 1
  }
  const toOffset = pos => lineOffsets[pos.line] + pos.character
  const sorted = [...edits].sort((a, b) => toOffset(b.range.start) - toOffset(a.range.start))
  let out = text
  for (const e of sorted) {
    const start = toOffset(e.range.start)
    const end = toOffset(e.range.end)
    out = out.slice(0, start) + e.newText + out.slice(end)
  }
  return out
}

test('multi-entry references and cross-entry safe rename with versioned documentChanges', async () => {
  const model = [
    '/* 中文😀 model */',
    'pub struct Point {',
    '    pub x: i32,',
    '}',
    'pub fn read_point(p: Point) -> i32 {',
    '    return p.x;',
    '}',
    ''
  ].join('\n')
  const app = [
    'import model;',
    'pub fn main() -> i32 {',
    '    let x: i32 = 7;',
    '    // read_point in comment',
    '    let p = model.Point { x };',
    '    return model.read_point(p);',
    '}',
    ''
  ].join('\n')
  const other = [
    'import model;',
    'pub fn check() -> i32 {',
    '    let q = model.Point { x: 9 };',
    '    return model.read_point(q);',
    '}',
    ''
  ].join('\n')

  await withServer(exe, {'model.zil': model, 'app.zil': app, 'other.zil': other}, async s => {
    assert.equal(s.capabilities.referencesProvider, true)
    assert.deepEqual(s.capabilities.renameProvider, {prepareProvider: true})
    assert.deepEqual(s.capabilities.codeActionProvider, {codeActionKinds: ['quickfix']})

    s.open('model.zil', model, 1)
    s.open('app.zil', app, 2)
    s.open('other.zil', other, 3)
    await verify(s, 3, 'app.zil', 'Success')
    await verify(s, 3, 'other.zil', 'Success')

    const jobsBefore = s.jobs.length
    const qStart = s.queries.length

    // 1. References on `read_point` invoked from `app.zil` MUST find decl in `model.zil`
    //    AND callers in BOTH `app.zil` AND `other.zil` (ignoring the comment in `app.zil`).
    const refPos = posOf(app, 'read_point(p)')
    const refsWithDecl = await s.request('textDocument/references', {
      textDocument: {uri: s.uri('app.zil')},
      position: refPos,
      context: {includeDeclaration: true}
    })
    assert.equal(refsWithDecl.result.length, 3, JSON.stringify(refsWithDecl.result))
    const refFiles = refsWithDecl.result.map(l => l.uri).sort()
    assert.deepEqual(refFiles, [s.uri('app.zil'), s.uri('model.zil'), s.uri('other.zil')].sort())

    const refsNoDecl = await s.request('textDocument/references', {
      textDocument: {uri: s.uri('app.zil')},
      position: refPos,
      context: {includeDeclaration: false}
    })
    assert.equal(refsNoDecl.result.length, 2)

    // 2. prepareRename returns range+placeholder for symbol, null for comment & module name.
    const prepOk = await s.request('textDocument/prepareRename', {
      textDocument: {uri: s.uri('app.zil')},
      position: refPos
    })
    assert.equal(prepOk.result.placeholder, 'read_point')

    const prepComment = await s.request('textDocument/prepareRename', {
      textDocument: {uri: s.uri('app.zil')},
      position: posOf(app, 'read_point in comment')
    })
    assert.equal(prepComment.result, null)

    const prepModule = await s.request('textDocument/prepareRename', {
      textDocument: {uri: s.uri('app.zil')},
      position: posOf(app, 'model;')
    })
    assert.equal(prepModule.result, null)

    // Zero extra verify jobs during references & prepareRename.
    assert.equal(s.jobs.length, jobsBefore)
    await s.wait(() => s.queries.length >= qStart + 5, 'refactor query traces')
    assert(s.queries.slice(qStart).every(q => q.verificationRequests === 0))

    // 3. Cross-entry rename of `read_point` -> `load_point` produces versioned documentChanges
    //    across all 3 files with exact open document versions (1, 2, 3).
    const renameRes = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('app.zil')},
      position: refPos,
      newName: 'load_point'
    })
    const docChanges = renameRes.result.documentChanges
    assert.equal(docChanges.length, 3, JSON.stringify(docChanges))
    const byUri = new Map(docChanges.map(dc => [dc.textDocument.uri, dc]))
    assert.equal(byUri.get(s.uri('model.zil')).textDocument.version, 1)
    assert.equal(byUri.get(s.uri('app.zil')).textDocument.version, 2)
    assert.equal(byUri.get(s.uri('other.zil')).textDocument.version, 3)

    // 4. Rename struct field `x` -> `coord_x` expands shorthand pun `Point { x }` -> `Point { coord_x: x }`!
    const fieldRename = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('model.zil')},
      position: posOf(model, 'x: i32'),
      newName: 'coord_x'
    })
    const fByUri = new Map(fieldRename.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    const nextModel = applyTextEdits(model, fByUri.get(s.uri('model.zil')).edits)
    const nextApp = applyTextEdits(app, fByUri.get(s.uri('app.zil')).edits)
    const nextOther = applyTextEdits(other, fByUri.get(s.uri('other.zil')).edits)
    assert(nextModel.includes('pub coord_x: i32,'))
    assert(nextModel.includes('return p.coord_x;'))
    assert(nextApp.includes('let p = model.Point { coord_x: x };'), nextApp)
    assert(nextOther.includes('let q = model.Point { coord_x: 9 };'), nextOther)

    // Apply renamed files into live LSP session and verify full Layer-1 check passes!
    s.change('model.zil', 2, nextModel)
    s.change('app.zil', 3, nextApp)
    s.change('other.zil', 4, nextOther)
    await verify(s, 6, 'app.zil', 'Success')
    await verify(s, 6, 'other.zil', 'Success')

    // 5. Keyword and collision renames are rejected cleanly with InvalidParams (-32602).
    const badKw = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('model.zil')},
      position: posOf(nextModel, 'read_point'),
      newName: 'fn'
    })
    assert.equal(badKw.error.code, -32602)
  }, ['app.zil', 'other.zil'])
})

test('verified quick fixes resolve missing import, typo, and missing semicolon without widening mutability', async () => {
  const helper = 'pub fn answer() -> i32 { return 42; }\n'
  const brokenImport = 'pub fn main() -> i32 {\n    return helper.answer();\n}\n'
  const brokenTypo = 'pub fn main() -> i32 {\n    let counter: i32 = 9;\n    return countr;\n}\n'
  const brokenImmut = 'pub fn main() -> i32 {\n    let x: i32 = 1;\n    x = 2;\n    return x;\n}\n'

  await withServer(exe, {'helper.zil': helper, 'main.zil': brokenImport}, async s => {
    // 1. Missing sibling import quick fix
    s.open('main.zil', brokenImport, 1)
    await verify(s, 1, 'main.zil', 'SafeReject')
    const p1 = posOf(brokenImport, 'helper')
    const actions1 = await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: p1, end: {line: p1.line, character: p1.character + 6}},
      context: {diagnostics: []}
    })
    const impFix = actions1.result.find(a => a.title.includes('import helper;'))
    assert(impFix, JSON.stringify(actions1.result))
    assert.equal(impFix.kind, 'quickfix')
    const fixed1 = applyTextEdits(brokenImport, impFix.edit.documentChanges[0].edits)
    s.change('main.zil', 2, fixed1)
    await verify(s, 2, 'main.zil', 'Success')

    // 2. Unique local typo quick fix
    s.change('main.zil', 3, brokenTypo)
    await verify(s, 3, 'main.zil', 'SafeReject')
    const p2 = posOf(brokenTypo, 'countr')
    const actions2 = await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: p2, end: {line: p2.line, character: p2.character + 6}},
      context: {diagnostics: []}
    })
    const typoFix = actions2.result.find(a => a.title.includes('counter'))
    assert(typoFix, JSON.stringify(actions2.result))
    const fixed2 = applyTextEdits(brokenTypo, typoFix.edit.documentChanges[0].edits)
    s.change('main.zil', 4, fixed2)
    await verify(s, 4, 'main.zil', 'Success')

    // 3. Safety policy: immutable assignment MUST NOT produce an auto-edit widening mutability
    s.change('main.zil', 5, brokenImmut)
    await verify(s, 5, 'main.zil', 'SafeReject')
    const p3 = posOf(brokenImmut, 'x = 2')
    const actions3 = await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: p3, end: {line: p3.line, character: p3.character + 5}},
      context: {diagnostics: []}
    })
    assert.deepEqual(actions3.result, [])
  }, ['main.zil'])
})

test('safe rename updates open .zilp, unopened disk .zilp, and inline #spec contracts and rejects main entrypoint', async () => {
  const math = 'pub fn inc_pos(x: i64) -> i64 {\n    return x + 1;\n}\n'
  const mainSrc = 'import math;\npub fn main() -> i32 {\n    let v = math.inc_pos(5);\n    if v == 6 { return 0; }\n    return 1;\n}\n'
  const zilp = '// inc_pos comment stays intact\n#spec inc_pos {\n    requires 0 <= x && x < 100\n    no_trap\n    ensures result == x + 1\n}\n'

  // Case A: Unopened on-disk `.zilp` sidecar updated strictly via server edits + `main` rejected!
  await withServer(exe, {'math.zil': math, 'main.zil': mainSrc, 'math.zilp': zilp}, async s => {
    s.open('math.zil', math, 1)
    s.open('main.zil', mainSrc, 1)
    await verify(s, 2, 'main.zil', 'Success')

    // Entry-point `main` must be rejected by both prepareRename (null) and rename (-32602).
    const mainPrep = await s.request('textDocument/prepareRename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(mainSrc, 'main()')
    })
    assert.equal(mainPrep.result, null, JSON.stringify(mainPrep))
    const mainRename = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(mainSrc, 'main()'),
      newName: 'launch'
    })
    assert.equal(mainRename.error.code, -32602, JSON.stringify(mainRename))

    // Rename `inc_pos` -> `bump_pos` while `math.zilp` is NOT opened in editor.
    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('math.zil')},
      position: posOf(math, 'inc_pos'),
      newName: 'bump_pos'
    })
    assert(!rn.error, JSON.stringify(rn))
    const byUri = new Map(rn.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    assert(byUri.has(s.uri('math.zilp')), `missing unopened math.zilp edit: ${JSON.stringify(rn.result)}`)
    assert.equal(byUri.get(s.uri('math.zilp')).textDocument.version, null)

    const nextMath = applyTextEdits(math, byUri.get(s.uri('math.zil')).edits)
    const nextMain = applyTextEdits(mainSrc, byUri.get(s.uri('main.zil')).edits)
    const nextZilp = applyTextEdits(zilp, byUri.get(s.uri('math.zilp')).edits)
    assert(nextZilp.includes('#spec bump_pos {'), nextZilp)
    assert(nextZilp.includes('// inc_pos comment stays intact'), nextZilp)

    // Apply ONLY server edits (zero manual contract patching) and verify cleanly.
    // Also confirm decoupled ordinary zil-lsp does not advertise or serve Layer-2 prover RPCs.
    assert.equal(s.capabilities.codeLensProvider, undefined)
    assert.equal(s.capabilities.executeCommandProvider, undefined)
    const unsupportedProve = await s.request('zil/prove', {uri: s.uri('math.zil')})
    assert.equal(unsupportedProve.error?.code, -32601, JSON.stringify(unsupportedProve))

    s.change('math.zil', 2, nextMath)
    s.change('main.zil', 2, nextMain)
    s.open('math.zilp', nextZilp, 1)
    await verify(s, 5, 'main.zil', 'Success')

    // References on the renamed symbol now include the updated `.zilp` contract automatically.
    const refsAfter = await s.request('textDocument/references', {
      textDocument: {uri: s.uri('math.zil')},
      position: posOf(nextMath, 'bump_pos'),
      context: {includeDeclaration: true},
    })
    assert(!refsAfter.error, JSON.stringify(refsAfter))
    assert(
      refsAfter.result.some(loc => loc.uri === s.uri('math.zilp')),
      `expected updated math.zilp in post-rename references: ${JSON.stringify(refsAfter.result)}`,
    )
  }, ['main.zil'])

  // Case B: Open `.zilp` overlay updated with versioned TextDocumentEdit!
  await withServer(exe, {'math.zil': math, 'main.zil': mainSrc, 'math.zilp': zilp}, async s => {
    s.open('math.zil', math, 1)
    s.open('main.zil', mainSrc, 1)
    s.open('math.zilp', zilp, 7)
    await verify(s, 3, 'main.zil', 'Success')

    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('math.zil')},
      position: posOf(math, 'inc_pos'),
      newName: 'bump_pos'
    })
    assert(!rn.error, JSON.stringify(rn))
    const byUri = new Map(rn.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    assert(byUri.has(s.uri('math.zilp')), `missing open math.zilp edit: ${JSON.stringify(rn.result)}`)
    assert.equal(byUri.get(s.uri('math.zilp')).textDocument.version, 7)
    const nextZilp = applyTextEdits(zilp, byUri.get(s.uri('math.zilp')).edits)
    assert(nextZilp.includes('#spec bump_pos {'), nextZilp)
  }, ['main.zil'])

  // Case C: Inline `#spec` inside `.zil` updated strictly by server edits and stays Layer-1 verified!
  const inlineMath = 'pub fn inc_pos(x: i64) -> i64 {\n    return x + 1;\n}\n#spec inc_pos {\n    requires 0 <= x && x < 100\n    no_trap\n    ensures result == x + 1\n}\n'
  await withServer(exe, {'math.zil': inlineMath, 'main.zil': mainSrc}, async s => {
    s.open('math.zil', inlineMath, 1)
    s.open('main.zil', mainSrc, 1)
    await verify(s, 2, 'main.zil', 'Success')

    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('math.zil')},
      position: posOf(inlineMath, 'inc_pos'),
      newName: 'bump_pos'
    })
    assert(!rn.error, JSON.stringify(rn))
    const byUri = new Map(rn.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    const nextMath = applyTextEdits(inlineMath, byUri.get(s.uri('math.zil')).edits)
    const nextMain = applyTextEdits(mainSrc, byUri.get(s.uri('main.zil')).edits)
    assert(nextMath.includes('pub fn bump_pos(x: i64)'), nextMath)
    assert(nextMath.includes('#spec bump_pos {'), nextMath)
    s.change('math.zil', 2, nextMath)
    s.change('main.zil', 2, nextMain)
    await verify(s, 4, 'main.zil', 'Success')
  }, ['main.zil'])
})

test('quick fixes reject new/shifted errors, place semicolons at statement end, and respect context.only filtering', async () => {
  const helper = 'pub fn ok() -> i32 { return 1; }\npub fn flag() -> bool { return true; }\n'
  const newTypeErr = 'pub fn main() -> i32 {\n    let a = helper.ok();\n    let b = helper.ok();\n    let bad: i32 = helper.flag();\n    return a + b + bad;\n}\n'
  const missingMember = 'pub fn main() -> i32 {\n    let a = helper.ok();\n    let b = helper.missing();\n    return a + b;\n}\n'
  const cleanImportErr = 'pub fn main() -> i32 {\n    return helper.ok();\n}\n'
  const missingSemi = 'pub fn main() -> i32 {\n    let n: i32 = 1\n    return n;\n}\n'

  await withServer(exe, {'helper.zil': helper, 'main.zil': newTypeErr}, async s => {
    // 1. 3 errors -> 1 new type mismatch MUST be rejected.
    s.open('main.zil', newTypeErr, 1)
    await verify(s, 1, 'main.zil', 'SafeReject')
    const p1 = posOf(newTypeErr, 'helper.ok()')
    const a1 = await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: p1, end: {line: p1.line, character: p1.character + 6}},
      context: {diagnostics: []}
    })
    assert.deepEqual(a1.result, [], JSON.stringify(a1.result))

    // 2. Requesting fix on helper.missing() MUST be rejected even when helper.ok() exists.
    s.change('main.zil', 2, missingMember)
    await verify(s, 2, 'main.zil', 'SafeReject')
    const p2 = posOf(missingMember, 'helper.missing()')
    const a2 = await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: p2, end: {line: p2.line, character: p2.character + 14}},
      context: {diagnostics: []}
    })
    assert.deepEqual(a2.result, [], JSON.stringify(a2.result))

    // 3. context.only: ["refactor"] MUST NOT return quickfix; ["quickfix"] MUST return it.
    s.change('main.zil', 3, cleanImportErr)
    await verify(s, 3, 'main.zil', 'SafeReject')
    const p3 = posOf(cleanImportErr, 'helper')
    const onlyRefactor = await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: p3, end: {line: p3.line, character: p3.character + 6}},
      context: {diagnostics: [], only: ['refactor']}
    })
    assert.deepEqual(onlyRefactor.result, [], JSON.stringify(onlyRefactor.result))
    const onlyQuickfix = await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: p3, end: {line: p3.line, character: p3.character + 6}},
      context: {diagnostics: [], only: ['quickfix']}
    })
    assert(onlyQuickfix.result.some(a => a.title.includes('import helper;')), JSON.stringify(onlyQuickfix.result))

    // 4. Semicolon quick fix places `;` at end of `let n: i32 = 1`, NOT `;return n;`.
    s.change('main.zil', 4, missingSemi)
    await s.wait(() => s.jobs.find(j => j.kind === 'parse'
      && j.path === s.path('main.zil') && j.revision === 4), 'parse revision 4')
    await s.barrier()
    const p4 = posOf(missingSemi, 'return n;')
    const a4 = await s.request('textDocument/codeAction', {
      textDocument: {uri: s.uri('main.zil')},
      range: {start: p4, end: {line: p4.line, character: p4.character + 6}},
      context: {diagnostics: []}
    })
    const semiFix = a4.result.find(a => a.title.includes('`;`'))
    assert(semiFix, JSON.stringify(a4.result))
    const fixedSemi = applyTextEdits(missingSemi, semiFix.edit.documentChanges[0].edits)
    assert(fixedSemi.includes('let n: i32 = 1;\n    return n;'), fixedSemi)
    assert(!fixedSemi.includes(';return'), fixedSemi)
    s.change('main.zil', 5, fixedSemi)
    await verify(s, 5, 'main.zil', 'Success')
  }, ['main.zil'])
})

test('rename rejects formal result/quantifier capture, allows count/len/sum params, updates field #asserts, and scopes shadowed #asserts', async () => {
  // 1. `x -> result` in `ensures result == x` (inline + sidecar) MUST be rejected!
  const sameInline = 'pub fn same(x: i64) -> i64 {\n    return 0;\n}\n#spec same {\n    ensures result == x\n}\npub fn main() -> i32 { return same(1):>i32; }\n'
  await withServer(exe, {'main.zil': sameInline}, async s => {
    s.open('main.zil', sameInline, 1)
    await verify(s, 1, 'main.zil', 'Success')
    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(sameInline, 'x: i64'),
      newName: 'result',
    })
    assert(rn.error, `expected rename x -> result in inline #spec to be rejected, got ${JSON.stringify(rn)}`)
  }, ['main.zil'])

  const sameSrc = 'pub fn same(x: i64) -> i64 {\n    return 0;\n}\npub fn main() -> i32 { return same(1):>i32; }\n'
  const sameZilp = '#spec same {\n    ensures result == x\n}\n'
  await withServer(exe, {'main.zil': sameSrc, 'main.zilp': sameZilp}, async s => {
    s.open('main.zil', sameSrc, 1)
    await verify(s, 1, 'main.zil', 'Success')
    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(sameSrc, 'x: i64'),
      newName: 'result',
    })
    assert(rn.error, `expected rename x -> result in .zilp to be rejected, got ${JSON.stringify(rn)}`)
  }, ['main.zil'])

  // 2. Quantifier capture (`x -> k` in failing AND valid contracts) MUST be rejected!
  const qBad = 'pub fn qbad(x: i64) -> i64 { return 0; }\n#spec qbad {\n    ensures forall k: i64, k == x\n}\npub fn main() -> i32 { return qbad(1):>i32; }\n'
  const qGood = 'pub fn qgood(x: i64) -> i64 { return x + 1; }\n#spec qgood {\n    requires 0 <= x && x < 100\n    no_trap\n    ensures forall k: i64, (k == x) ==> (result == k + 1)\n}\npub fn main() -> i32 { return qgood(1):>i32; }\n'
  await withServer(exe, {'main.zil': qBad}, async s => {
    s.open('main.zil', qBad, 1)
    await verify(s, 1, 'main.zil', 'Success')
    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(qBad, 'x: i64'),
      newName: 'k',
    })
    assert(rn.error, `expected quantifier capture x -> k to be rejected, got ${JSON.stringify(rn)}`)
  }, ['main.zil'])

  await withServer(exe, {'main.zil': qGood}, async s => {
    s.open('main.zil', qGood, 1)
    await verify(s, 1, 'main.zil', 'Success')
    const rnBad = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(qGood, 'x: i64'),
      newName: 'k',
    })
    assert(rnBad.error, `expected valid-contract quantifier capture x -> k to be rejected, got ${JSON.stringify(rnBad)}`)
    const rnOk = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(qGood, 'x: i64'),
      newName: 'inp',
    })
    assert(!rnOk.error, JSON.stringify(rnOk))
    const next = applyTextEdits(qGood, rnOk.result.documentChanges[0].edits)
    assert(next.includes('ensures forall k: i64, (k == inp) ==> (result == k + 1)'), next)
  }, ['main.zil'])

  // 3. Parameters named `count`, `len`, `sum` rename cleanly without false-positive rejection.
  const agg = 'pub fn agg(count: i64, len: i64, sum: i64) -> i64 {\n    return count + len + sum;\n}\n#spec agg {\n    requires 0 <= count && count < 100 && 0 <= len && len < 100 && 0 <= sum && sum < 100\n    no_trap\n    ensures result == count + len + sum\n}\npub fn main() -> i32 { return agg(1, 2, 3):>i32; }\n'
  await withServer(exe, {'main.zil': agg}, async s => {
    s.open('main.zil', agg, 1)
    await verify(s, 1, 'main.zil', 'Success')
    let cur = agg
    let ver = 1
    for (const [oldName, newName] of [['count', 'n_items'], ['len', 'width'], ['sum', 'total']]) {
      const rn = await s.request('textDocument/rename', {
        textDocument: {uri: s.uri('main.zil')},
        position: posOf(cur, `${oldName}: i64`),
        newName,
      })
      assert(!rn.error, `param ${oldName} -> ${newName} failed: ${JSON.stringify(rn)}`)
      cur = applyTextEdits(cur, rn.result.documentChanges[0].edits)
      ver += 1
      s.change('main.zil', ver, cur)
      await verify(s, ver, 'main.zil', 'Success')
    }
    assert(cur.includes('ensures result == n_items + width + total'), cur)
  }, ['main.zil'])

  // 4. Field rename updates `#assert` on unannotated local and `.zilp` cleanly.
  const fieldSrc = 'pub struct Counter {\n    pub val: i64,\n}\npub fn read_counter(c: Counter) -> i64 {\n    let cur = c;\n    #assert cur.val >= 0;\n    return cur.val;\n}\npub fn main() -> i32 {\n    let c = Counter { val: 5 };\n    return read_counter(c):>i32;\n}\n'
  const fieldZilp = '#spec read_counter {\n    requires c.val >= 0\n    ensures result == c.val\n}\n'
  await withServer(exe, {'main.zil': fieldSrc, 'main.zilp': fieldZilp}, async s => {
    s.open('main.zil', fieldSrc, 1)
    s.open('main.zilp', fieldZilp, 1)
    await verify(s, 2, 'main.zil', 'Success')
    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(fieldSrc, 'val: i64'),
      newName: 'amount',
    })
    assert(!rn.error, JSON.stringify(rn))
    const byUri = new Map(rn.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    const nextMain = applyTextEdits(fieldSrc, byUri.get(s.uri('main.zil')).edits)
    const nextZilp = applyTextEdits(fieldZilp, byUri.get(s.uri('main.zilp')).edits)
    assert(nextMain.includes('#assert cur.amount >= 0;'), nextMain)
    assert(nextZilp.includes('ensures result == c.amount'), nextZilp)
    s.change('main.zil', 2, nextMain)
    s.change('main.zilp', 2, nextZilp)
    await verify(s, 4, 'main.zil', 'Success')
  }, ['main.zil'])

  // 4b. Field rename also updates `#inv` type invariant clauses.
  const invSrc = 'pub struct Counter {\n    pub val: i64,\n}\n#inv Counter {\n    invariant self.val >= 0\n}\npub fn main() -> i32 {\n    let c = Counter { val: 5 };\n    return c.val:>i32;\n}\n'
  await withServer(exe, {'main.zil': invSrc}, async s => {
    s.open('main.zil', invSrc, 1)
    await verify(s, 1, 'main.zil', 'Success')
    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: posOf(invSrc, 'val: i64'),
      newName: 'amount',
    })
    assert(!rn.error, JSON.stringify(rn))
    const nextInv = applyTextEdits(invSrc, rn.result.documentChanges[0].edits)
    assert(nextInv.includes('invariant self.amount >= 0'), nextInv)
  }, ['main.zil'])

  // 5. Inner vs outer same-name locals scope `#assert` strictly to its own lexical binding.
  const scopedSrc = 'pub fn scoped() -> i64 {\n    let x: i64 = 1;\n    {\n        let x: i64 = 2;\n        #assert x == 2;\n    }\n    #assert x == 1;\n    return x;\n}\npub fn main() -> i32 { return scoped():>i32; }\n'
  await withServer(exe, {'main.zil': scopedSrc}, async s => {
    s.open('main.zil', scopedSrc, 1)
    await verify(s, 1, 'main.zil', 'Success')
    const outerPos = posOf(scopedSrc, 'let x: i64 = 1;')
    const rn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: {line: outerPos.line, character: outerPos.character + 4},
      newName: 'outer_x',
    })
    assert(!rn.error, JSON.stringify(rn))
    const next = applyTextEdits(scopedSrc, rn.result.documentChanges[0].edits)
    assert(next.includes('let outer_x: i64 = 1;'), next)
    assert(next.includes('let x: i64 = 2;\n        #assert x == 2;'), next)
    assert(next.includes('#assert outer_x == 1;'), next)
  }, ['main.zil'])
})

test('formal rename distinguishes call target from same-name parameter across inline, disk, and unsaved .zilp', async () => {
  const baseCode = [
    'fn flip(b: bool) -> bool { return !b; }',
    'fn flag(b: bool) -> bool { return b; }',
    'pub fn probe(flip: bool) -> bool { return !flip; }',
    'pub fn main() -> i32 {',
    '    if probe(true) { return 1; }',
    '    return 0;',
    '}',
    '',
  ].join('\n')
  const specBlock = '#spec probe {\n    ensures result == flip(flip)\n}\n'
  const inlineSrc = baseCode + specBlock

  // 1. Inline `#spec`: references + param flip->flag + fn flip->invert + fn flip->flag rejected.
  await withServer(exe, {'main.zil': inlineSrc}, async s => {
    s.open('main.zil', inlineSrc, 1)
    await verify(s, 1, 'main.zil', 'Success')
    const fnPos = posOf(inlineSrc, 'fn flip(')
    const fnIdPos = {line: fnPos.line, character: fnPos.character + 3}
    const paramPos = posOf(inlineSrc, 'probe(flip: bool)')
    const paramIdPos = {line: paramPos.line, character: paramPos.character + 6}
    const callPos = posOf(inlineSrc, 'flip(flip)')
    const argPos = {line: callPos.line, character: callPos.character + 5}

    const paramRefs = await s.request('textDocument/references', {
      textDocument: {uri: s.uri('main.zil')},
      position: paramIdPos,
      context: {includeDeclaration: true},
    })
    assert(paramRefs.result.some(r => r.range.start.line === argPos.line && r.range.start.character === argPos.character), JSON.stringify(paramRefs.result))
    assert(!paramRefs.result.some(r => r.range.start.line === callPos.line && r.range.start.character === callPos.character), JSON.stringify(paramRefs.result))

    const fnRefs = await s.request('textDocument/references', {
      textDocument: {uri: s.uri('main.zil')},
      position: fnIdPos,
      context: {includeDeclaration: true},
    })
    assert(fnRefs.result.some(r => r.range.start.line === callPos.line && r.range.start.character === callPos.character), JSON.stringify(fnRefs.result))
    assert(!fnRefs.result.some(r => r.range.start.line === argPos.line && r.range.start.character === argPos.character), JSON.stringify(fnRefs.result))

    const rnParam = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: paramIdPos,
      newName: 'flag',
    })
    assert(!rnParam.error, JSON.stringify(rnParam))
    const patchedParam = applyTextEdits(inlineSrc, rnParam.result.documentChanges[0].edits)
    assert(patchedParam.includes('pub fn probe(flag: bool) -> bool { return !flag; }'), patchedParam)
    assert(patchedParam.includes('ensures result == flip(flag)'), patchedParam)
    assert(!patchedParam.includes('flag(flag)'), patchedParam)

    const rnFn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: fnIdPos,
      newName: 'invert',
    })
    assert(!rnFn.error, JSON.stringify(rnFn))
    const patchedFn = applyTextEdits(inlineSrc, rnFn.result.documentChanges[0].edits)
    assert(patchedFn.includes('fn invert(b: bool) -> bool { return !b; }'), patchedFn)
    assert(patchedFn.includes('pub fn probe(flip: bool) -> bool { return !flip; }'), patchedFn)
    assert(patchedFn.includes('ensures result == invert(flip)'), patchedFn)

    const rnCollide = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: fnIdPos,
      newName: 'flag',
    })
    assert(rnCollide.error, `expected fn flip -> flag collision to fail, got ${JSON.stringify(rnCollide)}`)
  }, ['main.zil'])

  // 2. Unopened on-disk `.zilp` sidecar.
  await withServer(exe, {'main.zil': baseCode, 'main.zilp': specBlock}, async s => {
    s.open('main.zil', baseCode, 1)
    await verify(s, 1, 'main.zil', 'Success')
    const fnPos = posOf(baseCode, 'fn flip(')
    const fnIdPos = {line: fnPos.line, character: fnPos.character + 3}
    const paramPos = posOf(baseCode, 'probe(flip: bool)')
    const paramIdPos = {line: paramPos.line, character: paramPos.character + 6}

    const rnParam = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: paramIdPos,
      newName: 'flag',
    })
    assert(!rnParam.error, JSON.stringify(rnParam))
    const byUriP = new Map(rnParam.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    const diskZilpParam = applyTextEdits(specBlock, byUriP.get(s.uri('main.zilp')).edits)
    assert(diskZilpParam.includes('ensures result == flip(flag)') && !diskZilpParam.includes('flag(flag)'), diskZilpParam)

    const rnFn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: fnIdPos,
      newName: 'invert',
    })
    assert(!rnFn.error, JSON.stringify(rnFn))
    const byUriF = new Map(rnFn.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    const diskZilpFn = applyTextEdits(specBlock, byUriF.get(s.uri('main.zilp')).edits)
    assert(diskZilpFn.includes('ensures result == invert(flip)'), diskZilpFn)
  }, ['main.zil'])

  // 3. Unsaved open `.zilp` sidecar (overlay differs from disk).
  const diskPlaceholder = '#spec probe {\n    ensures result == !flip\n}\n'
  const unsavedZilp = '#spec probe {\n    requires flip || !flip\n    ensures result == flip(flip)\n}\n'
  await withServer(exe, {'main.zil': baseCode, 'main.zilp': diskPlaceholder}, async s => {
    s.open('main.zil', baseCode, 1)
    s.open('main.zilp', unsavedZilp, 1)
    await verify(s, 2, 'main.zil', 'Success')
    const fnPos = posOf(baseCode, 'fn flip(')
    const fnIdPos = {line: fnPos.line, character: fnPos.character + 3}
    const paramPos = posOf(baseCode, 'probe(flip: bool)')
    const paramIdPos = {line: paramPos.line, character: paramPos.character + 6}

    const rnParam = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: paramIdPos,
      newName: 'flag',
    })
    assert(!rnParam.error, JSON.stringify(rnParam))
    const byUriP = new Map(rnParam.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    const nextZilpP = applyTextEdits(unsavedZilp, byUriP.get(s.uri('main.zilp')).edits)
    assert(nextZilpP.includes('requires flag || !flag') && nextZilpP.includes('ensures result == flip(flag)') && !nextZilpP.includes('flag(flag)'), nextZilpP)

    const rnFn = await s.request('textDocument/rename', {
      textDocument: {uri: s.uri('main.zil')},
      position: fnIdPos,
      newName: 'invert',
    })
    assert(!rnFn.error, JSON.stringify(rnFn))
    const byUriF = new Map(rnFn.result.documentChanges.map(dc => [dc.textDocument.uri, dc]))
    const nextZilpF = applyTextEdits(unsavedZilp, byUriF.get(s.uri('main.zilp')).edits)
    assert(nextZilpF.includes('requires flip || !flip') && nextZilpF.includes('ensures result == invert(flip)'), nextZilpF)
  }, ['main.zil'])
})
