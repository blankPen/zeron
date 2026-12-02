-- The account's side of Settings: your profile and your username. Each is
-- the edge's, through the host (src/settings.rs, src/auth.rs); the pages
-- read these states and ask for what changes them. Every change shows at
-- once and goes back if the edge refuses it, saying why in a toast.
--
--   store.me:get()            { first_name?, last_name?, name?, email? }?
--   store.username:get()      your username, or nil
--   store.status:get()[what]  "loading" | "ready" | "failed" (me, username)
--   store.load_me / load_username / rename / set_title / set_photo /
--   delete_account

local host = require("@app/screens/settings/host")
local api = require("@account/api")
local auth = require("@account/auth")
local toast = require("@ds/toast")

local M = {}

export type Me = {
	first_name: string?,
	last_name: string?,
	name: string?,
	email: string?,
	-- What you do, under your name; your photo's address (your own, else
	-- the one your sign-in gave).
	title: string?,
	avatar: string?,
}

M.me = ui.state("settings_me", nil :: Me?)
M.username = ui.state("settings_username", nil :: string?)
M.status = ui.state("settings_status", {} :: { [string]: string })
-- Your photo as last heard, by whose it is: kept across launches so the
-- sidebar shows it before anything is asked (`M.photo()`).
local photo_cache = ui.persist("account_photo", { user = "", avatar = "" })

local function set_status(what: string, s: string)
	M.status:set_key(what, s)
end

function M.state(what: string): string
	return M.status:get()[what] or "loading"
end

-- Each load's answers count only while it is the latest of its kind.
local latest: { [string]: number } = {}
local function ask(what: string): () -> boolean
	latest[what] = (latest[what] or 0) + 1
	local mine = latest[what]
	return function()
		return latest[what] == mine
	end
end

local function said(err: any): string
	return if type(err) == "table" or type(err) == "userdata" then err.message else tostring(err)
end

-- What a refusal says, said as what happened (each a key, read in the
-- locale shown when it's said).
local SAYS: { [string]: string } = {
	not_found = "settings.store.says.not_found",
	invalid = "settings.store.says.invalid",
	too_large = "settings.store.says.too_large",
	try_again = "settings.store.says.try_again",
	timed_out = "settings.store.says.timed_out",
	outdated = "settings.engine.outdated",
}
function M.says(word: string?): string
	local key = SAYS[word or ""]
	return if key then ui.t(key):get() else api.says(word)
end

local function failed(title: Message, err: any)
	toast.show { title = title:get(), body = M.says(said(err)), tone = "danger" }
end

-- Your profile as the edge answers it: kept, and its photo for the sidebar.
local function heard_me(me: Me)
	M.me:set(me)
	local u = auth.user:peek()
	if u then
		photo_cache:set({ user = u.id, avatar = me.avatar or "" })
	end
end

-- Your photo's address, the signed-in account's ("" none).
function M.photo(): string
	local u = auth.user:get()
	local cached = photo_cache:get()
	return if u and cached.user == u.id then cached.avatar else ""
end

-- Photos as files to show (a script's `ui.image` takes files only): each
-- address's local copy, fetched once by the host (`account.photo_file`) and
-- kept across launches; an address never changes what it shows.
local photo_files = ui.persist("account_photo_files", {} :: { [string]: string })
local fetching = ui.state("account_photo_fetching", {} :: { [string]: boolean })

-- `url`'s file ("" until it's here, or for none). Tracked.
function M.photo_file(url: string?): string
	if not url or url == "" then
		return ""
	end
	return photo_files:get()[url] or ""
end

local function want(url: string?)
	if not url or url == "" or photo_files:peek()[url] or fetching:peek()[url] then
		return
	end
	fetching:set_key(url, true)
	host.call("account.photo_file", { url = url }):after(function(path: string?)
		if path and path ~= "" then
			photo_files:set_key(url, path)
		end
	end, function() end)
end

-- The photos shown: yours.
ui.effect(function()
	want(M.photo())
	local me = M.me:get()
	want(me and me.avatar)
end)

function M.load_me()
	local current = ask("me")
	if M.me:peek() == nil then
		set_status("me", "loading")
	end
	host.call("account.me"):after(function(me: any)
		if current() then
			heard_me(me)
			set_status("me", "ready")
		end
	end, function()
		if current() then
			set_status("me", "failed")
		end
	end)
end

-- Your username, or nil (none chosen yet).
function M.load_username()
	local current = ask("username")
	if M.username:peek() == nil then
		set_status("username", "loading")
	end
	api.username():after(function(name: string?)
		if current() then
			M.username:set(name)
			set_status("username", "ready")
		end
	end, function()
		if current() then
			set_status("username", "failed")
		end
	end)
end

-- Your name: shown at once; back as it was if refused. `done(ok)` once it's
-- settled.
function M.rename(name: string, done: ((ok: boolean) -> ())?)
	local before = M.me:peek()
	local first, rest = string.match(name, "^%s*(%S+)%s*(.-)%s*$")
	M.me:set({
		first_name = first,
		last_name = if rest and rest ~= "" then rest else nil,
		name = name,
		email = if before then before.email else nil,
	})
	host.call("account.rename", name):after(function(me: any)
		heard_me(me)
		if done then
			done(true)
		end
	end, function(err: any)
		M.me:set(before)
		failed(ui.t("settings.store.couldnt_save_name"), err)
		if done then
			done(false)
		end
	end)
end

-- Signed out: nothing of the account stays.
-- Your title (nil or "" clears it): shown at once, back as it was if
-- refused. `done(ok)` once it's settled.
function M.set_title(title: string?, done: ((ok: boolean) -> ())?)
	local before = M.me:peek()
	local t = if title and string.match(title, "%S") then string.match(title, "^%s*(.-)%s*$") else nil
	if before then
		local next = table.clone(before) :: any
		next.title = t
		M.me:set(next)
	end
	host.call("account.set_title", t or ""):after(function(me: any)
		heard_me(me)
		if done then
			done(true)
		end
	end, function(err: any)
		M.me:set(before)
		failed(ui.t("settings.store.couldnt_save_title"), err)
		if done then
			done(false)
		end
	end)
end

-- Your photo: the square `crop` ({ x, y, side }, in the picture's pixels) cut
-- from the picture at `path`, or none (`path` nil). `done(ok)` once settled.
function M.set_photo(path: string?, crop: { x: number, y: number, side: number }?, done: ((ok: boolean) -> ())?)
	local call = if path and crop
		then host.call("account.set_photo", { path = path, x = crop.x, y = crop.y, side = crop.side })
		else host.call("account.remove_photo")
	call:after(function(me: any)
		heard_me(me)
		if done then
			done(true)
		end
	end, function(err: any)
		failed(if path then ui.t("settings.store.couldnt_change_photo") else ui.t("settings.store.couldnt_remove_photo"), err)
		if done then
			done(false)
		end
	end)
end

-- Deletes your account (`confirm`, your address typed back). The engine
-- deletes it only just after you've signed in again (no agent on this Mac
-- can): asked for that, the browser opens on signing in again and
-- `signing_in()` is told, then the deletion lands once you have.
-- `done(word)`: nil once it's gone, else what stopped it ("invalid",
-- "cancelled", "timed_out", …).
function M.delete_account(confirm: string, done: (word: string?) -> (), signing_in: (() -> ())?)
	host.call("account.delete", { confirm = confirm }):after(function()
		done(nil)
	end, function(err: any)
		local word = said(err)
		if word ~= "step_up_required" then
			done(word)
			return
		end
		if signing_in then
			signing_in()
		end
		host.call("account.delete_signed_in", { confirm = confirm }):after(function()
			done(nil)
		end, function(again: any)
			done(said(again))
		end)
	end)
end

-- Stops waiting for that sign-in (its `done` says "cancelled").
function M.cancel_delete()
	host.invoke("account.cancel_step_up")
end

function M.forget()
	ui.batch(function()
		M.me:set(nil)
		M.username:set(nil)
		M.status:set({})
		photo_cache:set({ user = "", avatar = "" })
	end)
end

return M
