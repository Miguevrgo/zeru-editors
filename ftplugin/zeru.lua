vim.bo.commentstring = "// %s"
vim.bo.shiftwidth = 4
vim.bo.tabstop = 4
vim.bo.expandtab = true

if vim.api.nvim_get_runtime_file("parser/zeru.*", false)[1] then
  vim.treesitter.start(0, "zeru")
end
