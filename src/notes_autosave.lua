local buffer = vim.api.nvim_get_current_buf()
local path = vim.api.nvim_buf_get_name(buffer)
local snapshot = vim.fs.dirname(path) .. "/autosave.md"
local next_snapshot = snapshot .. ".next"
local idle_ms = 350
local timer = vim.uv.new_timer()

vim.cmd.syntax("enable")
vim.bo[buffer].filetype = "markdown"
vim.bo[buffer].fixendofline = false

vim.api.nvim_create_autocmd("BufWritePost", {
    buffer = buffer,
    callback = function()
        -- Publish the completed write atomically so Dactyl never reads half a draft.
        local lines = vim.fn.readfile(path, "b")
        if vim.fn.writefile(lines, next_snapshot, "b") ~= 0 then
            error("Could not stage the notes write")
        end
        local renamed, reason = vim.uv.fs_rename(next_snapshot, snapshot)
        if not renamed then
            error(reason)
        end
    end,
})

vim.api.nvim_create_autocmd({ "TextChanged", "TextChangedI", "TextChangedP", "InsertLeave" }, {
    buffer = buffer,
    callback = function()
        timer:start(idle_ms, 0, vim.schedule_wrap(function()
            if vim.api.nvim_buf_is_loaded(buffer) and vim.bo[buffer].modified then
                vim.api.nvim_buf_call(buffer, function()
                    vim.cmd.update()
                end)
            end
        end))
    end,
})

-- Neovim's TUI can run separately from the process that owns this buffer.
-- Ask that process to finish the edit when Dactyl receives a shutdown signal.
local finish_command = "DactylFinishNotes"
vim.api.nvim_create_user_command(finish_command, function()
    if vim.api.nvim_buf_is_loaded(buffer) then
        local written, reason = pcall(vim.api.nvim_buf_call, buffer, vim.cmd.update)
        if not written and vim.bo[buffer].modified then
            error(reason)
        end
    end

    vim.cmd.qall()
end, {})

local shutdown_poll_ms = 100
local stop_file = vim.fs.dirname(path) .. "/editor.stop"
local shutdown_timer = vim.uv.new_timer()
shutdown_timer:start(shutdown_poll_ms, shutdown_poll_ms, vim.schedule_wrap(function()
    if not vim.uv.fs_stat(stop_file) then
        return
    end

    shutdown_timer:stop()
    vim.api.nvim_input("<Esc>:" .. finish_command .. "<CR>")
end))
