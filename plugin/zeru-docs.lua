if vim.fn.has("nvim-0.11") == 0 then return end

local api = vim.api
local ns = api.nvim_create_namespace("zeru.docs")

-- Markdown's Tree-sitter highlight covers Vim syntax, so lift the token
-- colors above it without changing the Markdown buffer's syntax.
local function highlight(buf)
  if not api.nvim_buf_is_loaded(buf) then return end
  api.nvim_buf_clear_namespace(buf, ns, 0, -1)
  local code, rows = {}, {}
  local inside = false
  for i, line in ipairs(api.nvim_buf_get_lines(buf, 0, -1, false)) do
    if line:match("^%s*```") then
      inside = line:match("^%s*```zeru%f[%W]")
    elseif inside then
      table.insert(code, line)
      table.insert(rows, i - 1)
    end
  end
  if #code == 0 then return end

  local tmp = api.nvim_create_buf(false, true)
  api.nvim_buf_set_lines(tmp, 0, -1, false, code)
  api.nvim_buf_call(tmp, function()
    vim.cmd.runtime("syntax/zeru.vim")
    vim.cmd([[syntax match Function /\<\h\w*\ze(/]])
    for i, line in ipairs(code) do
      local start, group = 0, 0
      for col = 0, #line do
        local id = vim.fn.synID(i, col + 1, 1)
        if id ~= group then
          if group ~= 0 then
            api.nvim_buf_set_extmark(buf, ns, rows[i], start, {
              end_col = col, hl_group = vim.fn.synIDattr(group, "name"), priority = 110,
            })
          end
          start, group = col, id
        end
      end
    end
  end)
  api.nvim_buf_delete(tmp, { force = true })
end

api.nvim_create_autocmd("FileType", {
  pattern = { "markdown", "blink-cmp-documentation" },
  callback = function(ev)
    local buf = ev.buf
    if vim.bo[buf].buftype ~= "nofile" or vim.b[buf].zeru_docs then return end
    vim.b[buf].zeru_docs = true
    local refresh = vim.schedule_wrap(function() highlight(buf) end)
    refresh()
    if ev.match == "blink-cmp-documentation" then
      api.nvim_buf_attach(buf, false, { on_lines = refresh })
    end
  end,
})
