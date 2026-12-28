-- Real Neovim headless end-to-end daily-workflow verifier for `zil-lsp`.
-- Invoked by `tools/ci/run_neovim_e2e.py` against a real temporary multi-file ZIL project.

local M = {}

local function fail(msg)
  io.stderr:write("NEOVIM_E2E_FAIL: " .. msg .. "\n")
  vim.cmd("cq 1")
end

local function assert_eq(actual, expected, label)
  if actual ~= expected then
    fail(string.format("%s: expected %s, got %s", label, vim.inspect(expected), vim.inspect(actual)))
  end
end

local function assert_true(cond, label)
  if not cond then
    fail("assertion failed: " .. label)
  end
end

local function wait_for(timeout_ms, pred, label)
  local ok = vim.wait(timeout_ms, pred, 15)
  if not ok then
    fail("timed out waiting for: " .. label)
  end
end

local function req_sync(client, bufnr, method, params, timeout_ms)
  local done = false
  local out_err, out_res = nil, nil
  local ok, req_id = client.request(method, params, function(err, res)
    out_err = err
    out_res = res
    done = true
  end, bufnr)
  assert_true(ok and req_id ~= nil, "dispatch request " .. method)
  wait_for(timeout_ms or 5000, function() return done end, "reply for " .. method)
  return out_err, out_res
end

function M.run()
  local lsp_bin = vim.env.ZIL_LSP_BIN
  local project_dir = vim.env.ZIL_E2E_PROJECT
  assert_true(lsp_bin and lsp_bin ~= "", "ZIL_LSP_BIN must be set")
  assert_true(project_dir and project_dir ~= "", "ZIL_E2E_PROJECT must be set")

  local proof_statuses = {}
  local main_path = project_dir .. "/main.zil"
  local math_path = project_dir .. "/math.zil"
  local helper_path = project_dir .. "/helper.zil"
  local math_zilp_path = project_dir .. "/math.zilp"

  vim.filetype.add({ extension = { zil = "zil", zilp = "zilp" } })

  -- Open main.zil in real Neovim buffer and attach native vim.lsp.start.
  vim.cmd("edit " .. vim.fn.fnameescape(main_path))
  local main_buf = vim.api.nvim_get_current_buf()

  local client_id = vim.lsp.start({
    name = "zil-lsp",
    cmd = { lsp_bin },
    root_dir = project_dir,
    capabilities = vim.lsp.protocol.make_client_capabilities(),
    handlers = {
      ["zil/proofStatus"] = function(_, result)
        if type(result) == "table" then
          table.insert(proof_statuses, result)
        end
      end,
    },
  })
  assert_true(client_id ~= nil, "vim.lsp.start returned client_id")
  vim.lsp.buf_attach_client(main_buf, client_id)

  local client = vim.lsp.get_client_by_id(client_id)
  assert_true(client ~= nil, "client active")

  -- Open math.zil and helper.zil in real Neovim buffers attached to the same LSP client.
  vim.cmd("badd " .. vim.fn.fnameescape(math_path))
  local math_buf = vim.fn.bufnr(math_path)
  vim.fn.bufload(math_buf)
  vim.lsp.buf_attach_client(math_buf, client_id)

  vim.cmd("badd " .. vim.fn.fnameescape(helper_path))
  local helper_buf = vim.fn.bufnr(helper_path)
  vim.fn.bufload(helper_buf)
  vim.lsp.buf_attach_client(helper_buf, client_id)

  -- Wait for initialize handshake & initial clean verification.
  wait_for(5000, function()
    return client.initialized == true
  end, "client initialized")

  -- Step 1: Unsaved edit in math.zil introducing a type error -> real Neovim diagnostic!
  vim.api.nvim_buf_set_lines(math_buf, 0, -1, false, {
    "pub fn inc_pos(x: i64) -> i64 {",
    "    return true;",
    "}",
  })
  wait_for(5000, function()
    return #vim.diagnostic.get(math_buf) > 0
  end, "type error diagnostic in math.zil")
  local type_diags = vim.diagnostic.get(math_buf)
  assert_true(
    type_diags[1].message:find("expected", 1, true) ~= nil,
    "structured type mismatch message: " .. type_diags[1].message
  )

  -- Restore math.zil -> diagnostics clear.
  vim.api.nvim_buf_set_lines(math_buf, 0, -1, false, {
    "pub fn inc_pos(x: i64) -> i64 {",
    "    return x + 1;",
    "}",
  })
  wait_for(5000, function()
    return #vim.diagnostic.get(math_buf) == 0 and #vim.diagnostic.get(main_buf) == 0
  end, "clean diagnostics after fixing math.zil")

  -- Step 2: Unsaved borrow conflict in main.zil -> real structured diagnostic!
  local clean_main = vim.api.nvim_buf_get_lines(main_buf, 0, -1, false)
  vim.api.nvim_buf_set_lines(main_buf, 0, -1, false, {
    "import math;",
    "pub fn main() -> i32 {",
    "    var x: i32 = 1;",
    "    let r = x^;",
    "    x = 2;",
    "    return r.*;",
    "}",
  })
  wait_for(5000, function()
    return #vim.diagnostic.get(main_buf) > 0
  end, "borrow conflict diagnostic in main.zil")
  -- Restore clean main.zil.
  vim.api.nvim_buf_set_lines(main_buf, 0, -1, false, clean_main)
  wait_for(5000, function()
    return #vim.diagnostic.get(main_buf) == 0
  end, "clean diagnostics after restoring main.zil")

  -- Step 3: Hover, Definition, Completion, References across files.
  local main_uri = vim.uri_from_bufnr(main_buf)
  local math_uri = vim.uri_from_bufnr(math_buf)

  local err_h, hover = req_sync(client, main_buf, "textDocument/hover", {
    textDocument = { uri = main_uri },
    position = { line = 3, character = 18 },
  })
  assert_true(err_h == nil and hover ~= nil and hover.contents ~= nil, "hover on math.inc_pos")
  assert_true(hover.contents.value:find("inc_pos", 1, true) ~= nil, "hover mentions inc_pos")

  local err_d, def = req_sync(client, main_buf, "textDocument/definition", {
    textDocument = { uri = main_uri },
    position = { line = 3, character = 18 },
  })
  assert_true(err_d == nil and def ~= nil, "definition on math.inc_pos")
  local def_loc = def[1] or def
  assert_eq(def_loc.uri, math_uri, "definition jumps to math.zil")

  local err_c, comp = req_sync(client, main_buf, "textDocument/completion", {
    textDocument = { uri = main_uri },
    position = { line = 3, character = 17 },
    context = { triggerKind = 1 },
  })
  assert_true(err_c == nil and comp ~= nil, "completion at math.")
  local items = comp.items or comp
  local found_inc = false
  for _, it in ipairs(items) do
    if it.label == "inc_pos" then found_inc = true end
  end
  assert_true(found_inc, "completion suggests inc_pos")

  local err_r, refs = req_sync(client, math_buf, "textDocument/references", {
    textDocument = { uri = math_uri },
    position = { line = 0, character = 8 },
    context = { includeDeclaration = true },
  })
  assert_true(
    err_r == nil and refs ~= nil and #refs == 3,
    "references finds decl + cross-file call + .zilp contract"
  )

  -- Step 4: PrepareRename + Safe Rename applied via vim.lsp.util.apply_workspace_edit!
  local err_pr, prep = req_sync(client, math_buf, "textDocument/prepareRename", {
    textDocument = { uri = math_uri },
    position = { line = 0, character = 8 },
  })
  assert_true(err_pr == nil and prep ~= nil and prep.placeholder == "inc_pos", "prepareRename placeholder")

  local err_rn, edit = req_sync(client, math_buf, "textDocument/rename", {
    textDocument = { uri = math_uri },
    position = { line = 0, character = 8 },
    newName = "bump_pos",
  })
  assert_true(err_rn == nil and edit ~= nil and edit.documentChanges ~= nil, "rename returned versioned documentChanges")
  vim.lsp.util.apply_workspace_edit(edit, client.offset_encoding or "utf-16")

  local math_after = table.concat(vim.api.nvim_buf_get_lines(math_buf, 0, -1, false), "\n")
  local main_after = table.concat(vim.api.nvim_buf_get_lines(main_buf, 0, -1, false), "\n")
  assert_true(math_after:find("pub fn bump_pos", 1, true) ~= nil, "math.zil updated by rename")
  assert_true(main_after:find("math.bump_pos(5)", 1, true) ~= nil, "main.zil updated by rename")
  wait_for(5000, function()
    return #vim.diagnostic.get(main_buf) == 0 and #vim.diagnostic.get(math_buf) == 0
  end, "zero diagnostics after applying cross-file rename")

  -- Step 5: CodeAction quick fix for missing sibling import, applied in Neovim!
  vim.api.nvim_buf_set_lines(main_buf, 0, -1, false, {
    "import math;",
    "",
    "pub fn main() -> i32 {",
    "    let v = math.bump_pos(5) + helper.extra();",
    "    if v == 16 {",
    "        return 0;",
    "    }",
    "    return 1;",
    "}",
  })
  wait_for(5000, function()
    return #vim.diagnostic.get(main_buf) > 0
  end, "missing import error on helper.extra()")

  local err_ca, actions = req_sync(client, main_buf, "textDocument/codeAction", {
    textDocument = { uri = main_uri },
    range = {
      start = { line = 3, character = 31 },
      ["end"] = { line = 3, character = 45 },
    },
    context = { diagnostics = {} },
  })
  assert_true(err_ca == nil and actions ~= nil and #actions >= 1, "codeAction returned missing-import fix")
  local import_action = nil
  for _, act in ipairs(actions) do
    if act.title and act.title:find("import helper", 1, true) then
      import_action = act
      break
    end
  end
  assert_true(import_action ~= nil and import_action.edit ~= nil, "found import helper quick fix")
  vim.lsp.util.apply_workspace_edit(import_action.edit, client.offset_encoding or "utf-16")
  wait_for(5000, function()
    return #vim.diagnostic.get(main_buf) == 0
  end, "zero diagnostics after applying missing-import quick fix")

  -- Step 6: Save buffers (:wall) -> Verify stays clean (also persists renamed math.zilp!).
  vim.cmd("silent wall")
  wait_for(5000, function()
    return #vim.diagnostic.get(main_buf) == 0 and #vim.diagnostic.get(math_buf) == 0
  end, "clean after saving all buffers")

  -- Step 7: Attach server-renamed `math.zilp` WITHOUT any manual contract rewrite,
  -- verify CodeLens and `zil/prove` -> Proved immediately!
  vim.cmd("badd " .. vim.fn.fnameescape(math_zilp_path))
  local zilp_buf = vim.fn.bufnr(math_zilp_path)
  vim.fn.bufload(zilp_buf)
  vim.lsp.buf_attach_client(zilp_buf, client_id)
  local zilp_uri = vim.uri_from_bufnr(zilp_buf)

  local zilp_after = table.concat(vim.api.nvim_buf_get_lines(zilp_buf, 0, -1, false), "\n")
  assert_true(
    zilp_after:find("#spec bump_pos", 1, true) ~= nil,
    "math.zilp updated automatically by server rename (no manual edit)"
  )

  local err_cl, lenses = req_sync(client, zilp_buf, "textDocument/codeLens", {
    textDocument = { uri = zilp_uri },
  })
  assert_true(err_cl == nil and lenses ~= nil and #lenses == 1, "codeLens found #spec bump_pos in math.zilp")
  assert_eq(lenses[1].command.command, "zil.prove", "codeLens invokes zil.prove")

  local err_p0, initial_ok = req_sync(client, zilp_buf, "zil/prove", {
    uri = zilp_uri,
    level = "smt",
    solver = "z3",
  }, 10000)
  assert_true(err_p0 == nil and initial_ok ~= nil, "post-rename zil/prove returned result")
  assert_eq(initial_ok.status, "Proved", "server-renamed math.zilp proves Proved with zero manual fixes")

  -- Now inject an unsaved failing spec for `bump_pos` to verify counterexample & diagnostic!
  vim.api.nvim_buf_set_lines(zilp_buf, 0, -1, false, {
    "#spec bump_pos {",
    "    requires 0 <= x && x < 100",
    "    no_trap",
    "    ensures result == x + 2",
    "}",
  })

  local err_pf, fail_res = req_sync(client, zilp_buf, "zil/prove", {
    uri = zilp_uri,
    level = "smt",
    solver = "z3",
  }, 10000)
  assert_true(err_pf == nil and fail_res ~= nil, "zil/prove returned result")
  assert_eq(fail_res.status, "Failed", "unsaved failing .zilp returns Failed")
  assert_true(fail_res.failures[1].counterexample ~= nil, "counterexample surfaced in Neovim")
  wait_for(5000, function()
    local ds = vim.diagnostic.get(zilp_buf)
    return #ds > 0 and ds[1].source == "zil-prove"
  end, "zil-prove error diagnostic published in Neovim .zilp buffer")

  -- Fix `.zilp` in Neovim -> proof diagnostic clears immediately, then re-prove passes!
  vim.api.nvim_buf_set_lines(zilp_buf, 0, -1, false, {
    "#spec bump_pos {",
    "    requires 0 <= x && x < 100",
    "    no_trap",
    "    ensures result == x + 1 && result > 0",
    "}",
  })
  wait_for(5000, function()
    return #vim.diagnostic.get(zilp_buf) == 0
  end, "zil-prove diagnostic cleared immediately after editing .zilp")

  local err_pok, ok_res = req_sync(client, zilp_buf, "zil/prove", {
    uri = zilp_uri,
    level = "smt",
    solver = "z3",
  }, 10000)
  assert_true(err_pok == nil and ok_res ~= nil, "second zil/prove returned result")
  assert_eq(ok_res.status, "Proved", "fixed unsaved .zilp proves cleanly")
  assert_true(#proof_statuses >= 3, "received Failed, Invalidated, and Proved zil/proofStatus notifications")

  vim.lsp.stop_client(client_id, true)
  io.stdout:write(vim.json.encode({
    ok = true,
    steps = {
      "open_multifile",
      "unsaved_type_error",
      "unsaved_borrow_conflict",
      "hover_definition_completion_references",
      "prepare_and_apply_cross_file_rename",
      "apply_verified_missing_import_quickfix",
      "save_and_verify",
      "codelens_explicit_prove_counterexample_invalidate_reprove",
    },
    proofStatuses = #proof_statuses,
  }) .. "\n")
  vim.cmd("qa!")
end

M.run()
