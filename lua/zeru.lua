local root = vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":p:h:h")
local prefix = vim.fn.stdpath("data") .. "/zeru"
local binary = prefix .. "/bin/zeru-lsp"
local parser = prefix .. "/parser/zeru.so"
local M = {}

function M.server()
  if vim.fn.executable(binary) == 1 then return binary end
  local built = root .. "/server/target/release/zeru-lsp"
  return vim.fn.executable(built) == 1 and built or "zeru-lsp"
end

local function enable()
  if vim.uv.fs_stat(parser) then
    vim.opt.runtimepath:append(prefix)
    for _, buf in ipairs(vim.api.nvim_list_bufs()) do
      if vim.api.nvim_buf_is_loaded(buf) and vim.bo[buf].filetype == "zeru" then
        vim.treesitter.start(buf, "zeru")
      end
    end
  end
  if vim.fn.executable(M.server()) == 1 then
    vim.lsp.enable("zeru")
  end
end

-- Starts with what is installed, and on the first Zeru buffer fetches the
-- nightly when it changed: used at once on a first install, after a restart
-- on an update.
function M.setup()
  local ready = vim.fn.executable(binary) == 1 and vim.uv.fs_stat(parser) ~= nil
  if ready or vim.g.zeru_auto_install == false then
    enable()
  end
  if vim.g.zeru_auto_install == false then return end
  vim.api.nvim_create_autocmd("FileType", {
    pattern = "zeru",
    once = true,
    callback = function()
      vim.system({ "sh", root .. "/install.sh", prefix }, { text = true }, vim.schedule_wrap(function(result)
        if result.code ~= 0 then
          if not ready then vim.notify("Zeru install failed: " .. result.stderr, vim.log.levels.WARN) end
        elseif not ready then
          enable()
        elseif result.stdout:find("updated") then
          vim.notify("Zeru: a new nightly is installed, restart Neovim to use it")
        end
      end))
    end,
  })
end

return M
