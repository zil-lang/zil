-- Native Neovim (>= 0.9) LSP configuration for ZIL (`zil-lsp`).
-- Zero external plugins and zero external proof tools (Lean/Z3/cvc5) required.
--
-- Usage in init.lua:
--   require("zil-lsp").setup({ cmd = { "zil-lsp" } })
-- or directly:
--   :luafile /path/to/zil/editors/neovim/zil-lsp.lua

local M = {}

local function find_root(fname)
  local found = vim.fs.find({ "Zil.toml", ".git" }, { path = fname, upward = true })
  if #found > 0 then
    return vim.fs.dirname(found[1])
  end
  return vim.fs.dirname(fname)
end

function M.setup(opts)
  opts = opts or {}
  local cmd = opts.cmd or { vim.env.ZIL_LSP_BIN or "zil-lsp" }

  vim.filetype.add({
    extension = {
      zil = "zil",
      zilp = "zilp",
    },
  })

  local group = vim.api.nvim_create_augroup("ZilLsp", { clear = true })

  vim.api.nvim_create_autocmd("FileType", {
    group = group,
    pattern = { "zil", "zilp" },
    callback = function(args)
      local fname = vim.api.nvim_buf_get_name(args.buf)
      if fname == "" then
        return
      end
      local root_dir = find_root(fname)
      local client_id = vim.lsp.start({
        name = "zil-lsp",
        cmd = cmd,
        root_dir = root_dir,
        capabilities = vim.lsp.protocol.make_client_capabilities(),
        on_attach = function(_, bufnr)
          local map = function(mode, lhs, rhs, desc)
            vim.keymap.set(mode, lhs, rhs, { buffer = bufnr, silent = true, desc = desc })
          end
          map("n", "gd", vim.lsp.buf.definition, "ZIL: Go to definition")
          map("n", "K", vim.lsp.buf.hover, "ZIL: Hover")
          map("n", "gr", vim.lsp.buf.references, "ZIL: Find references")
          map("n", "<leader>rn", vim.lsp.buf.rename, "ZIL: Safe rename")
          map("n", "<leader>ca", vim.lsp.buf.code_action, "ZIL: Quick fix / code action")
        end,
      })
      if client_id then
        vim.lsp.buf_attach_client(args.buf, client_id)
      end
    end,
  })
end

-- Auto-setup when sourced directly via `:luafile`.
if not pcall(debug.getlocal, 4, 1) then
  M.setup()
end

return M
