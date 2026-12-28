-- Native Neovim (>= 0.9) LSP configuration for ZIL (`zil-lsp`).
-- Zero external plugins required.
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
        handlers = {
          ["zil/proofStatus"] = function(_, result)
            if type(result) ~= "table" then
              return
            end
            local status = result.status or "Unknown"
            local level = result.level or ""
            local msg = string.format("[ZIL Prove] %s %s", status, level)
            if status == "Failed" or status == "Error" then
              vim.notify(msg, vim.log.levels.ERROR)
            elseif status == "Incomplete" or status == "Invalidated" then
              vim.notify(msg, vim.log.levels.WARN)
            else
              vim.notify(msg, vim.log.levels.INFO)
            end
          end,
        },
        on_attach = function(client, bufnr)
          local map = function(mode, lhs, rhs, desc)
            vim.keymap.set(mode, lhs, rhs, { buffer = bufnr, silent = true, desc = desc })
          end
          map("n", "gd", vim.lsp.buf.definition, "ZIL: Go to definition")
          map("n", "K", vim.lsp.buf.hover, "ZIL: Hover")
          map("n", "gr", vim.lsp.buf.references, "ZIL: Find references")
          map("n", "<leader>rn", vim.lsp.buf.rename, "ZIL: Safe rename")
          map("n", "<leader>ca", vim.lsp.buf.code_action, "ZIL: Quick fix / code action")
          map("n", "<leader>cl", vim.lsp.codelens.refresh, "ZIL: Refresh formal proof lenses")

          vim.api.nvim_buf_create_user_command(bufnr, "ZilProve", function(cmd_opts)
            local level = cmd_opts.fargs[1] or "smt"
            local solver = cmd_opts.fargs[2] or "z3"
            local strict = cmd_opts.bang
            client.request("zil/prove", {
              uri = vim.uri_from_bufnr(bufnr),
              level = level,
              solver = solver,
              strict = strict,
            }, function(err, res)
              if err then
                vim.notify("[ZIL Prove] " .. tostring(err.message or err), vim.log.levels.ERROR)
              elseif type(res) == "table" then
                vim.notify(
                  string.format(
                    "[ZIL Prove] %s (%s, %dms)",
                    tostring(res.status),
                    tostring(res.level),
                    tonumber(res.elapsedMs) or 0
                  ),
                  vim.log.levels.INFO
                )
              end
            end, bufnr)
          end, { nargs = "*", bang = true, desc = "Run explicit ZIL formal verification" })

          vim.api.nvim_buf_create_user_command(bufnr, "ZilCancelProve", function()
            client.request("zil/cancelProve", {}, function() end, bufnr)
          end, { desc = "Cancel active ZIL formal verification" })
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
