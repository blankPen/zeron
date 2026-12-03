-- Settings → Devices: the computers your sessions sync across, the
-- shipping app's Devices (crates/ui settings/devices.rs): this one first,
-- each with its system, the Zeron it runs, and whether it's there now or
-- when it last was. Each row's ⋯ renames it in place (every device then
-- shows the name) and removes another one from your account: gone from the
-- list everywhere and never dialed again, its sessions and projects kept
-- (the engine's `removeDevice`). Not this device (its own Zeron writes it
-- back as it starts), and not one online now (its Zeron is running, maybe
-- with sessions working, and they'd drop out from under it): Remove says
-- why instead.
--
-- The list is the engine's (account/sessions `now.devices`), a keyed
-- `Settings.Each`, so a device coming online, renamed, or arriving changes
-- its row alone. Before the engine answers, skeleton rows hold its place;
-- with no engine, a callout says so.

local ds = require("@ds")
local Menu = require("@ds/menu")
local locale = require("@ds/locale")
local toast = require("@ds/toast")
local status = require("@ds/status")
local sessions = require("@account/sessions")
local host = require("@app/screens/settings/host")
local search = require("@app/screens/settings/search")
local rename = require("@app/screens/settings/rename_row")

local M = {}

M.ID = "devices"
M.TITLE = "Devices"

search.index(M.ID, ui.t("settings.devices.title"), ui.t("settings.devices.terms"), {
	{ key = "devices", title = ui.t("settings.devices.yours.label"), terms = ui.t("settings.devices.yours.terms") },
	{ key = "devices", title = ui.t("settings.devices.rename_one.label"), terms = ui.t("settings.devices.rename_one.terms") },
	{ key = "devices", title = ui.t("settings.devices.remove_one.label"), terms = ui.t("settings.devices.remove_one.terms") },
})

local PLATFORMS: { [string]: string } = {
	macos = "macOS",
	linux = "Linux",
	windows = "Windows",
	ios = "iOS",
	android = "Android",
}

-- What the line under a device's name says: its system, its Zeron, and
-- whether it's there (in the locale shown: read where it's drawn).
function M.describe(d: sessions.Device, now: number): string
	local parts = { PLATFORMS[d.platform] or d.platform }
	if d.version then
		table.insert(parts, `v{d.version}`)
	end
	-- (This device says so in its badge, as the gallery's device rows do.)
	if d.here then
		return table.concat(parts, " · ")
	elseif d.online then
		table.insert(parts, ui.t("settings.devices.online"):get())
	elseif d.seen then
		table.insert(parts, ui.t("settings.devices.last_seen", { ago = status.ago(math.max(0, now - d.seen)) }):get())
	else
		table.insert(parts, ui.t("settings.devices.offline"):get())
	end
	return table.concat(parts, " · ")
end


-- Renaming: which device (its id; "" none) and the name being typed.
-- Removing: which one is asked about, and whether that's on its way.
local renaming = ui.state("settings_device_renaming", "")
local new_name = ui.state("settings_device_name", "")
local removing = ui.state("settings_device_removing", "")
-- (Its name as it was asked about: the dialog keeps it while it leaves, the
-- device gone by then.)
local removing_name = ui.state("settings_device_removing_name", "")
local removing_open = ui.state("settings_device_removing_open", false)
local removing_busy = ui.state("settings_device_removing_busy", false)
-- Names saved and not yet back from the engine, by device: shown meanwhile,
-- so a rename never flickers back to the old name.
local pending = ui.state("settings_device_pending_names", {} :: { [string]: string })

local function device(id: string): sessions.Device?
	for _, d in sessions.devices:get() or {} do
		if d.id == id then
			return d
		end
	end
	return nil
end

local function trimmed(s: string): string
	return string.match(s, "^%s*(.-)%s*$") or ""
end

local function name_of(d: sessions.Device): string
	return pending:get()[d.id] or d.name
end

local function set_pending(id: string, name: string?)
	pending:set_key(id, name)
end

-- What the engine sends back settles a pending name.
ui.effect(function()
	local waiting = pending:get()
	for id, name in waiting do
		local d = device(id)
		if not d or d.name == name then
			set_pending(id, nil)
		end
	end
end)

-- Why a change didn't go, in words (an outcome word from the host).
local function why(err: any): string
	local word = if type(err) == "string" then err elseif type(err) == "table" or type(err) == "userdata" then err.message else nil
	if word == "offline" then
		return ui.t("settings.engine.offline"):get()
	elseif word == "online" then
		return ui.t("settings.devices.online_now"):get()
	elseif word == "outdated" then
		return ui.t("settings.engine.outdated"):get()
	end
	return ui.t("settings.devices.try_later"):get()
end

local function save_rename(id: string)
	local name = trimmed(new_name:peek())
	renaming:set("")
	local d = device(id)
	if not d or name == "" or name == name_of(d) then
		return
	end
	set_pending(id, name)
	sessions.rename_device(id, name):after(function() end, function(err: any)
		set_pending(id, nil)
		toast.show { title = ui.t("settings.devices.couldnt_rename"):get(), body = why(err), tone = "danger" }
	end)
end

local function remove()
	local id = removing:peek()
	if id == "" or removing_busy:peek() then
		return
	end
	removing_busy:set(true)
	sessions.remove_device(id):after(function()
		ui.batch(function()
			removing_busy:set(false)
			removing_open:set(false)
		end)
	end, function(err: any)
		ui.batch(function()
			removing_busy:set(false)
			removing_open:set(false)
		end)
		toast.show { title = ui.t("settings.devices.couldnt_remove"):get(), body = why(err), tone = "danger" }
	end)
end

-- A device's glyph, by its system (Settings' pages draw devices with it).
function M.icon(platform: string): any
	return if platform == "linux" then "remote-server" elseif platform == "ios" or platform == "android" then "smartphone" else "laptop"
end
local icon_of = M.icon

-- Which computer a per-device page shows (Providers, Plugins): a choice at
-- its title's end once there's more than this one, this one first, one
-- that's away saying so. `shown` is the device shown (nil: this one);
-- choosing one calls `choose` with its id. Built once: its options follow
-- the devices as they come, go and are renamed, and the choice follows
-- `shown`.
-- (`extra`: more choices after the computers, each `{ value, label, icon }`.)
function M.picker(shown: () -> string?, choose: (id: string) -> (), extra: (() -> { any })?): Node
	local function computers(): { sessions.Device }
		return sessions.computers(sessions.devices:get(), true)
	end
	local function here(): string
		for _, d in sessions.devices:get() or {} do
			if d.here then
				return d.id
			end
		end
		return ""
	end
	local function extras(): { any }
		return if extra then extra() else {}
	end
	return ui.show(
		function(): boolean
			return #computers() > 1 or #extras() > 0
		end,
		ui.component(function(): Node
			local chosen = ui.use_state(shown() or here())
			ui.effect(function()
				local id = shown() or here()
				if id ~= chosen:peek() then
					chosen:set(id)
				end
			end)
			return ds.Select {
				value = chosen,
				name = ui.t("settings.providers.device"),
				size = "sm",
				w = 200,
				options = function(): { any }
					local options = {}
					for _, d in computers() do
						table.insert(options, {
							value = d.id,
							label = d.name,
							icon = icon_of(d.platform),
							description = if not d.here and d.online == false then ui.t("settings.devices.offline") else nil,
						})
					end
					for _, e in extras() do
						table.insert(options, e)
					end
					return options
				end,
				on_change = choose,
			}
		end)({})
	)
end

-- The page's clock, which ticks the "last seen" lines over once a minute
-- while the page shows (M.view makes it; its rows read it).
local clock: State<number> = ui.state("settings_devices_clock", 0)

-- A device's row: its name (a field in its place while renaming), its
-- system and whether it's there, and its ⋯.
local function device_row(_d: sessions.Device, _i: number, d: State<sessions.Device>): Node
	local id = d:peek().id
	local menu_open = ui.use_state(false)
	local trigger = ui.ref()
	local function editing(): boolean
		return renaming:get() == id
	end
	-- (Back on the ⋯ once a rename is done, so the keyboard carries on.)
	local function refocus()
		ui.after(0, function()
			local el = trigger:peek()
			if el then
				el:focus()
			end
		end)
	end
	local more = ds.IconButton {
		icon = "more-horizontal",
		label = ui.t("settings.devices.more_for", { name = d:peek().name }),
		size = "md",
		tone = "quiet",
		on_click = function()
			menu_open:set(not menu_open:peek())
		end,
	}
	local function online(): boolean
		return d:get().online == true
	end
	local remove_row = Menu.Row {
		icon = "trash-bin-minimalistic",
		label = locale.s("settings.devices.remove"),
		danger = true,
		on_click = function()
			menu_open:set(false)
			removing:set(id)
			removing_name:set(name_of(d:peek()))
			removing_open:set(true)
		end,
	}
	-- (Online now: there, saying why it can't go yet.)
	local remove_later = Menu.Row {
		icon = "trash-bin-minimalistic",
		label = locale.s("settings.devices.remove"),
		description = locale.s("settings.devices.remove_online"),
		disabled = true,
	}
	local menu = ui.menu(Menu.panel {
		open = menu_open,
		anchor = more,
		placement = { side = "bottom", align = "end", offset = 4 },
		w = 232,
		Menu.Group {
			Menu.Row {
				icon = "pen",
				label = locale.s("settings.devices.rename"),
				on_click = function()
					menu_open:set(false)
					new_name:set(name_of(d:peek()))
					renaming:set(id)
				end,
			},
		},
		-- (Never this device: its own Zeron writes it back as it starts.)
		if d:peek().here
			then nil
			else ui.column {
				w_full = true,
				Menu.Rule {},
				Menu.Group {
					ui.show(function(): boolean
						return not online()
					end, remove_row),
					ui.show(online, remove_later),
				},
			},
	})
	local icon = icon_of(d:peek().platform)
	return rename.Row {
		row = ds.Settings.Row {
			label = function(): string
				return name_of(d:get())
			end,
			description = function(): string
				return M.describe(d:get(), clock:get())
			end,
			lead = rename.lead(icon),
			badge = if d:peek().here then ds.Badge { ui.t("settings.devices.this_device"), size = "sm" } else nil,
			truncate = true,
			control = ui.div { ref = trigger, menu },
		},
		lead = function(): Node
			return rename.lead(icon)
		end,
		editing = editing,
		value = new_name,
		name = ui.t("settings.devices.name_of", { name = d:peek().name }),
		can_save = function(): boolean
			return trimmed(new_name:get()) ~= ""
		end,
		on_save = function()
			save_rename(id)
			refocus()
		end,
		on_cancel = function()
			renaming:set("")
			refocus()
		end,
	}
end

-- What the list shows: the devices, or (none yet) whether they're on their
-- way, there's no engine to ask, or there are none.
local function list_kind(list: State<{ sessions.Device }>): string
	if #list:get() > 0 then
		return "devices"
	end
	local s = sessions.state:get()
	return if s == "offline" then "offline" elseif s == "ready" then "none" else "loading"
end

-- ── Pairing (docs/plans/2026-12-02-device-pairing.md) ─────────────────────
--
-- With no accounts, a device joins this device's **group** by showing a
-- pairing code here and entering it there. The engine's `Pairing*` methods
-- (local IPC only) mint the code, carry the claim, and hold the group key;
-- a script only shows the code and asks to approve, reject or revoke.
--
-- The section appears only on engines that run pairing (`ZERON_PAIRING=1`);
-- everywhere else `PairingStatus` fails and the section stays hidden, so
-- Settings looks exactly as it did.
local pairing = ui.state("settings_pairing", nil :: any)
local pairing_shown = ui.state("settings_pairing_enabled", false)
local pairing_code = ui.state("settings_pairing_code", nil :: any)
local pairing_claim = ui.state("settings_pairing_claim", nil :: any)
local pairing_pending = ui.state("settings_pairing_pending", {} :: { any })
local pairing_peers = ui.state("settings_pairing_peers", {} :: { any })
local pairing_error = ui.state("settings_pairing_error", "")
local pairing_busy = ui.state("settings_pairing_busy", false)
local pairing_join = ui.state("settings_pairing_join", "")
local pairing_tick = ui.state("settings_pairing_tick", os.time())
-- Renaming this device: whether the name is being typed, and what is typed.
local pairing_renaming = ui.state("settings_pairing_renaming", false)
local pairing_name = ui.state("settings_pairing_name", "")

local function pairing_call(method: string, params: any?): any
	-- (Through `host`, so a test can answer the pairing as the engine would.)
	return host.call("settings.engine", { method = method, params = params or {} })
end

local function pairing_fail(err: any)
	local word = if type(err) == "string" then err elseif type(err) == "table" or type(err) == "userdata" then err.message else nil
	pairing_error:set(tostring(word or ui.t("settings.pairing.try_later"):get()))
end

-- Latest answer wins: a later refresh discards the earlier one's.
local pairing_asked = 0
local function pairing_refresh()
	pairing_asked += 1
	local mine = pairing_asked
	pairing_call("PairingStatus"):after(function(answer: any)
		if mine ~= pairing_asked then
			return
		end
		ui.batch(function()
			pairing:set(answer)
			pairing_shown:set(true)
			pairing_error:set("")
			pairing_tick:set(os.time())
		end)
		pairing_call("PairingPending"):after(function(reply: any)
			if mine == pairing_asked then
				pairing_pending:set((reply or {}).claims or {})
			end
		end, function() end)
		pairing_call("PairingPeers"):after(function(reply: any)
			if mine == pairing_asked then
				pairing_peers:set((reply or {}).peers or {})
			end
		end, function() end)
	end, function(err: any)
		if mine ~= pairing_asked then
			return
		end
		-- Not a pairing engine ("outdated" is settings.engine's word for a
		-- method an older engine doesn't know; "pairing_disabled" for one
		-- that runs WorkOS accounts): no section, no error shown.
		if not pairing_shown:peek() then
			local word = if type(err) == "table" or type(err) == "userdata" then err.message else err
			if word == "outdated" or word == "pairing_disabled" then
				pairing_shown:set(false)
				return
			end
		end
		pairing_fail(err)
	end)
end

local function pairing_make_code()
	if pairing_busy:peek() then
		return
	end
	pairing_busy:set(true)
	pairing_call("PairingCode"):after(function(answer: any)
		ui.batch(function()
			pairing_busy:set(false)
			pairing_code:set(answer)
			pairing_tick:set(os.time())
			pairing_error:set("")
		end)
	end, function(err: any)
		pairing_busy:set(false)
		pairing_fail(err)
	end)
end

local function pairing_join_code()
	local text = trimmed(pairing_join:peek())
	if text == "" or pairing_busy:peek() then
		return
	end
	pairing_busy:set(true)
	pairing_call("PairingClaim", { code = text }):after(function(answer: any)
		ui.batch(function()
			pairing_busy:set(false)
			pairing_join:set("")
			pairing_claim:set(answer)
			pairing_error:set("")
		end)
		pairing_refresh()
	end, function(err: any)
		pairing_busy:set(false)
		pairing_fail(err)
	end)
end

local function pairing_resolve(claim_id: string, approve: boolean)
	if pairing_busy:peek() then
		return
	end
	pairing_busy:set(true)
	local method = if approve then "PairingApprove" else "PairingReject"
	-- `PairingApprove` carries the claim; the reply names the group and its
	-- members.
	pairing_call(method, { claimId = claim_id }):after(function()
		ui.batch(function()
			pairing_busy:set(false)
			pairing_error:set("")
			local list = table.clone(pairing_pending:peek())
			for i, c in list do
				if c.claimId == claim_id then
					table.remove(list, i)
					break
				end
			end
			pairing_pending:set(list)
		end)
		pairing_refresh()
	end, function(err: any)
		pairing_busy:set(false)
		pairing_fail(err)
	end)
end

local function pairing_revoke(device_id: string)
	if pairing_busy:peek() then
		return
	end
	pairing_busy:set(true)
	pairing_call("PairingRevoke", { deviceId = device_id }):after(function()
		ui.batch(function()
			pairing_busy:set(false)
			pairing_error:set("")
		end)
		pairing_refresh()
	end, function(err: any)
		pairing_busy:set(false)
		pairing_fail(err)
	end)
end

local function short_id(id: string?): string
	return string.sub(id or "", 1, 8)
end

-- The name this device goes by, as the group's other devices see it: the
-- relay keeps it, so it goes there (and is kept here for next time).
local function pairing_save_name()
	local name = trimmed(pairing_name:get())
	if name == "" or pairing_busy:get() then
		return
	end
	pairing_busy:set(true)
	pairing_call("PairingSetName", { name = name }):after(function()
		ui.batch(function()
			pairing_busy:set(false)
			pairing_renaming:set(false)
			pairing_error:set("")
		end)
		pairing_refresh()
	end, function(err: any)
		pairing_busy:set(false)
		pairing_fail(err)
	end)
end

-- Seconds left on a code or a claim, as a line ("9:42").
local function left(expires: number?): string
	if not expires then
		return ""
	end
	local remaining = math.max(0, expires - pairing_tick:get())
	return string.format("%d:%02d", math.floor(remaining / 60), remaining % 60)
end

-- The code itself, selectable, with a copy button.
local function pairing_code_line(code: () -> string): Node
	local copied = ui.use_state(false)
	return ui.row {
		w_full = true,
		gap = "$space.2",
		items = "center",
		pl = "$space.3",
		pr = "$space.1",
		py = "$space.1",
		rounded = "$radius.lg",
		bg = "$zeron.secondary.bg",
		ui.text {
			function(): string
				return code()
			end,
			grow = 1,
			min_w = 0,
			font = "$font.mono",
			text_size = "$font.size.xs",
			line_height = "$font.line.sm",
			color = "$text.primary",
			selectable = true,
			wrap = true,
		},
		ds.IconButton {
			icon = function()
				return if copied:get() then "check" else "copy"
			end,
			label = ui.t("settings.pairing.copy"),
			size = "sm",
			tone = "quiet",
			on_click = function()
				ui.clipboard.write(code())
				copied:set(true)
				ui.after(1200, function()
					copied:set(false)
				end)
			end,
		},
	}
end

-- The code as a picture to scan: a pairing code is far too long to read
-- out or to type, so it is drawn; the words stay beside it, to copy.
local function pairing_code_picture(): Node
	return ui.div {
		w_full = true,
		items = "center",
		justify = "center",
		py = "$space.2",
		ui.svg {
			src = function(): string
				local svg = (pairing_code:get() or {}).qrSvg or ""
				return if svg ~= "" then "code:" .. svg else ""
			end,
			w = 176,
			h = 176,
			shrink = 0,
			label = ui.t("settings.pairing.qr_label"),
		},
	}
end

local function pairing_status_row(): Node
	-- Renaming this device: the name the group's other devices see. It goes
	-- to the relay, which is where they read it from.
	local editing = function(): boolean
		return pairing_renaming:get()
	end
	return rename.Row {
		row = ds.Settings.Row {
			icon = "link",
			label = ui.t("settings.pairing.this_device"):get(),
			description = function(): string
				local s = pairing:get() or {}
				local name = s.name or ""
				if s.paired and s.groupId then
					return ui.t("settings.pairing.paired_as", { name = name, group = short_id(s.groupId) }):get()
				end
				return ui.t("settings.pairing.unpaired", { name = name }):get()
			end,
			truncate = true,
			control = ui.show(function(): boolean
				return not editing()
			end, ds.Button {
				ui.t("settings.pairing.rename"),
				size = "sm",
				tone = "ghost",
				on_click = function()
					pairing_name:set((pairing:get() or {}).name or "")
					pairing_renaming:set(true)
				end,
			}),
		},
		lead = function(): Node
			return rename.lead("link")
		end,
		editing = editing,
		value = pairing_name,
		name = ui.t("settings.pairing.name_of"),
		can_save = function(): boolean
			return trimmed(pairing_name:get()) ~= ""
		end,
		on_save = pairing_save_name,
		on_cancel = function()
			pairing_renaming:set(false)
		end,
	}
end

local function pairing_pending_row(_c: any, _i: number, claim: State<any>): Node
	local c = claim:get()
	return ds.Settings.Row {
		icon = "smartphone",
		label = function(): string
			return c.name or short_id(c.deviceId)
		end,
		description = function(): string
			return ui.t("settings.pairing.asks_to_pair", { device = c.name or short_id(c.deviceId) }):get()
		end,
		truncate = true,
		control = ui.row {
			gap = "$space.2",
			items = "center",
			ds.Button {
				ui.t("settings.pairing.approve"),
				size = "sm",
				tone = "primary",
				disabled = function(): boolean
					return pairing_busy:get()
				end,
				on_click = function()
					pairing_resolve(c.claimId, true)
				end,
			},
			ds.Button {
				ui.t("settings.pairing.reject"),
				size = "sm",
				tone = "ghost",
				disabled = function(): boolean
					return pairing_busy:get()
				end,
				on_click = function()
					pairing_resolve(c.claimId, false)
				end,
			},
		},
	}
end

local function pairing_peer_row(_p: any, _i: number, peer: State<any>): Node
	local p = peer:get()
	return ds.Settings.Row {
		icon = "laptop",
		label = function(): string
			return p.name or short_id(p.deviceId)
		end,
		description = function(): string
			return ui.t("settings.pairing.peer_id", { id = short_id(p.deviceId) }):get()
		end,
		truncate = true,
		control = ds.Button {
			ui.t("settings.pairing.revoke"),
			size = "sm",
			tone = "ghost",
			disabled = function(): boolean
				return pairing_busy:get()
			end,
			on_click = function()
				pairing_revoke(p.deviceId)
			end,
		},
	}
end

-- What the section shows under the status: the code (once minted), the claim
-- waiting for the other device, or the two ways to pair.
local function pairing_controls(): Node
	local busy = function(): boolean
		return pairing_busy:get()
	end
	local function idle(): boolean
		return pairing_code:get() == nil and pairing_claim:get() == nil
	end
	return ui.column {
		w_full = true,
		ui.show(function(): boolean
			return pairing_code:get() ~= nil
		end, ui.column {
			w_full = true,
				ds.Settings.Rule(),
				-- The picture to scan, and the words to copy.
				pairing_code_picture(),
				ui.text {
					ui.t("settings.pairing.qr_hint"),
					w_full = true,
					text_size = "$font.size.xs",
					line_height = "$font.line.sm",
					color = "$text.secondary",
					wrap = true,
				},
				ui.row {
					w_full = true,
					items = "center",
					gap = "$space.2",
					pairing_code_line(function(): string
						return (pairing_code:get() or {}).code or ""
					end),
					ui.text {
						function(): string
							return left((pairing_code:get() or {}).expiresAt)
						end,
						font = "$font.mono",
						text_size = "$font.size.xs",
						line_height = "$font.line.xs",
						color = "$text.tertiary",
					},
				},
				ds.Settings.Row {
					icon = "key",
					label = ui.t("settings.pairing.code_hint"),
					control = ds.Button {
						ui.t("settings.pairing.hide_code"),
						size = "sm",
						tone = "ghost",
						on_click = function()
							pairing_code:set(nil)
						end,
					},
				},
		}),
		ui.show(function(): boolean
			return pairing_claim:get() ~= nil
		end, ds.Settings.Group {
			ds.Settings.Row {
				icon = "clock",
				label = ui.t("settings.pairing.waiting_label"),
				description = function(): string
					local claim = pairing_claim:get() or {}
					return ui.t("settings.pairing.waiting_hint", { left = left(claim.expiresAt) }):get()
				end,
				control = ds.Button {
					ui.t("settings.pairing.cancel_wait"),
					size = "sm",
					tone = "ghost",
					on_click = function()
						pairing_claim:set(nil)
					end,
				},
			},
		}),
		ui.show(idle, ds.Settings.Group {
			ds.Settings.Row {
				icon = "key",
				label = ui.t("settings.pairing.show_label"),
				description = ui.t("settings.pairing.show_hint"),
				control = ds.Button {
					ui.t("settings.pairing.show"),
					size = "sm",
					tone = "secondary",
					disabled = busy,
					on_click = pairing_make_code,
				},
			},
			ds.Settings.Row {
				icon = "keyboard",
				label = ui.t("settings.pairing.enter_label"),
				description = ui.t("settings.pairing.enter_hint"),
				stacked = true,
				control = ui.column {
					w_full = true,
					gap = "$space.2",
					ds.TextField {
						value = pairing_join,
						name = ui.t("settings.pairing.enter_label"),
						placeholder = "ABCD-EFGH-…",
						w_full = true,
						disabled = busy,
						on_commit = function(text: string)
							pairing_join:set(text)
						end,
					},
					ds.Button {
						ui.t("settings.pairing.pair"),
						size = "sm",
						tone = "primary",
						self = "start",
						disabled = busy,
						on_click = pairing_join_code,
					},
				},
			},
		}),
	}
end

-- The section itself; `M.view` shows it only on a pairing engine.
function M.pairing_section(): Node
		return ds.Settings.Section {
		title = ui.t("settings.pairing.title"),
		description = ui.t("settings.pairing.description"),
		pairing_status_row(),
		ui.show(function(): boolean
			return #pairing_pending:get() > 0
		end, ds.Settings.Each(pairing_pending, pairing_pending_row, {
			key = function(c: any): string
				return c.claimId
			end,
		})),
		ui.column {
			w_full = true,
			pairing_controls(),
			ds.Settings.Rule(),
		},
		ui.show(function(): boolean
			return #pairing_peers:get() > 0
		end, ui.column {
			w_full = true,
			ds.Settings.Rule(),
			ds.Settings.Each(pairing_peers, pairing_peer_row, {
				key = function(p: any): string
					return p.deviceId
				end,
			}),
		}),
		ui.show(function(): boolean
			return pairing_error:get() ~= ""
		end, ds.Callout {
			tone = "danger",
			title = ui.t("settings.pairing.failed"),
			body = function(): string
				return pairing_error:get()
			end,
		}),
	}
end

-- ── The relay's address ───────────────────────────────────────────────────
--
-- The relay this installation syncs through. Settings keeps it in the
-- engine's data dir (`relay-url`), where a launch from Finder finds it too,
-- so the address outlives the app and the engine reads the same one.
local relay_url = ui.state("settings_relay_url", "")
local relay_source = ui.state("settings_relay_source", "")
local relay_edit = ui.state("settings_relay_edit", "")
local relay_error = ui.state("settings_relay_error", "")
local relay_busy = ui.state("settings_relay_busy", false)
local relay_loaded = ui.state("settings_relay_loaded", false)
local relay_saved = ui.state("settings_relay_saved", false)
-- What the address answered when last asked: "relay", "no_relay", "offline"
-- (empty until the first answer).
local relay_reach = ui.state("settings_relay_reach", "")
local relay_checking = ui.state("settings_relay_checking", false)

local function relay_read()
	relay_checking:set(true)
	host.call("settings.relay.get", {}):after(function(answer: any)
		ui.batch(function()
			relay_checking:set(false)
			relay_url:set(answer.url or "")
			relay_source:set(answer.source or "")
			relay_reach:set(answer.reach or "")
			-- The field starts with the address in use; a change the user
			-- makes is never overwritten by a later read.
			if not relay_loaded:get() then
				relay_edit:set(answer.url or "")
				relay_loaded:set(true)
			end
		end)
	end, function()
		ui.batch(function()
			relay_checking:set(false)
			relay_reach:set("offline")
		end)
	end)
end

local function relay_save()
	if relay_busy:get() then
		return
	end
	relay_busy:set(true)
	relay_error:set("")
	relay_saved:set(false)
	host.call("settings.relay.set", { url = relay_edit:peek() }):after(function(answer: any)
		ui.batch(function()
			relay_busy:set(false)
			relay_url:set(answer.url or relay_edit:peek())
			relay_source:set(answer.source or "file")
			relay_saved:set(true)
		end)
		-- What is in use now, and whether it answers.
		relay_read()
	end, function(err: any)
		relay_busy:set(false)
		local word = if type(err) == "table" or type(err) == "userdata" then err.message else err
		word = tostring(word or "")
		-- The host says what is wrong in its own word, the page says it in
		-- the reader's.
		if word == "invalid" then
			word = ui.t("settings.relay.invalid"):get()
		elseif word == "unreachable" then
			word = ui.t("settings.relay.unreachable"):get()
		elseif word == "not_relay" then
			word = ui.t("settings.relay.not_relay"):get()
		end
		relay_error:set(if word ~= "" then word else ui.t("settings.relay.failed"):get())
	end)
end

-- The relay's state, as a mark: green when a relay answers there, red when
-- it does not. The words are said in the row's own line under the address
-- (the mark is only a picture).
local function relay_status_mark(): Node
	-- The mark and its ink, in one place: green when a relay answers there,
	-- red when it does not.
	local function mark(): (string, string)
		local reach = relay_reach:get()
		if relay_checking:get() then
			return "info-circle", "$text.secondary"
		elseif reach == "relay" then
			return "check-circle", "$zeron.tone.success.ink"
		elseif reach == "no_relay" then
			return "danger-triangle", "$zeron.tone.danger.ink"
		elseif reach == "offline" then
			return "close-circle", "$zeron.tone.danger.ink"
		end
		return "info-circle", "$text.tertiary"
	end
	return ui.row {
		w = 28,
		h = 28,
		shrink = 0,
		items = "center",
		justify = "center",
		rounded = "$radius.lg",
		bg = "$zeron.secondary.bg",
		color = function(): string
			local _, ink = mark()
			return ink
		end,
		ds.Icon {
			name = function(): string
				local glyph = mark()
				return glyph
			end,
			size = 16,
		},
	}
end

-- The section: the address in use, and the one to use.
function M.relay_section(): Node
	local busy = function(): boolean
		return relay_busy:get()
	end
	return ds.Settings.Section {
		title = ui.t("settings.relay.title"),
		description = ui.t("settings.relay.description"),
		ds.Settings.Group {
			-- Whether a relay answers there: a mark beside the address, and
			-- the words under it.
			ds.Settings.Row {
				lead = relay_status_mark(),
				label = ui.t("settings.relay.current"),
				description = function(): string
					return relay_url:get()
				end,
				detail = function(): string
					if relay_checking:get() then
						return ui.t("settings.relay.checking"):get()
					end
					local reach = relay_reach:get()
					if reach == "relay" then
						return ui.t("settings.relay.reach_ok"):get()
					elseif reach == "no_relay" then
						return ui.t("settings.relay.reach_no_relay"):get()
					elseif reach == "offline" then
						return ui.t("settings.relay.reach_offline"):get()
					end
					return ""
				end,
				truncate = true,
				control = ds.Button {
					ui.t("settings.relay.recheck"),
					size = "sm",
					tone = "ghost",
					disabled = function(): boolean
						return relay_checking:get()
					end,
					on_click = relay_read,
				},
			},
			ds.Settings.Row {
				icon = "keyboard",
				label = ui.t("settings.relay.address"),
				description = function(): string
					if relay_source:get() == "env" then
						return ui.t("settings.relay.from_env"):get()
					end
					if relay_source:get() == "default" then
						return ui.t("settings.relay.from_default"):get()
					end
					return ""
				end,
				stacked = true,
				control = ui.column {
					w_full = true,
					gap = "$space.2",
					ds.TextField {
						value = relay_edit,
						name = ui.t("settings.relay.address"),
						placeholder = "https://relay.example.com",
						w_full = true,
						disabled = busy,
						on_commit = function(text: string)
							relay_edit:set(text)
						end,
					},
					ds.Button {
						ui.t("settings.relay.save"),
						size = "sm",
						tone = "primary",
						disabled = busy,
						on_click = relay_save,
					},
				},
			},
		},
		ui.show(function(): boolean
			return relay_error:get() ~= ""
		end, ds.Callout {
			tone = "danger",
			title = ui.t("settings.relay.failed"),
			body = function(): string
				return relay_error:get()
			end,
		}),
		ui.show(function(): boolean
			return relay_saved:get()
		end, ds.Callout {
			tone = "success",
			title = ui.t("settings.relay.saved"),
			body = function(): string
				return ui.t("settings.relay.saved_detail"):get()
			end,
		}),
	}
end

function M.view(): Node
	local list = ui.computed(function(): { sessions.Device }
		return sessions.computers(sessions.devices:get())
	end)
	clock = ui.use_state(os.time())
	ui.every(60000, function()
		clock:set(os.time())
		return true
	end)
	-- Pairing: a countdown while a code or claim shows, and a periodic
	-- refresh (cheap once paired: the engine answers from local state, and
	-- only an unpaired device asks the relay).
	ui.every(1000, function()
		pairing_tick:set(os.time())
		local code = pairing_code:get()
		if code and (code.expiresAt or 0) <= os.time() then
			pairing_code:set(nil)
		end
		return true
	end)
	ui.every(3000, function()
		pairing_refresh()
		return true
	end)
	-- The relay's address, once when the page opens; and the pairing, which
	-- the page shows as soon as it knows whether this engine pairs at all.
	ui.on_mount(relay_read)
	ui.on_mount(pairing_refresh)
	return ui.column {
		w_full = true,
		items = "center",
		ds.Settings.Page {
			title = ui.t("settings.devices.title"),
			description = ui.t("settings.devices.description"),
			ui.show(function(): boolean
				return pairing_shown:get()
			end, M.pairing_section()),
			search.anchor(
				"devices",
				ds.Settings.Section {
					ui.presence(function(): string
						return list_kind(list)
					end, function(kind: string): Node
						if kind == "loading" then
							-- (Said, not only drawn: the bars are hidden from assistive
							-- technology.)
							return ui.column {
								w_full = true,
								label = ui.t("common.loading"),
								live = "polite",
								ds.Settings.Group {
									ds.SkeletonRow { trail = 28 },
									ds.SkeletonRow { title = 110, line = 180, trail = 28 },
								},
							}
						elseif kind == "offline" then
							return ds.Callout {
								tone = "danger",
								title = ui.t("settings.devices.offline_title") :: any,
								body = ui.t("settings.engine.offline") :: any,
							}
						elseif kind == "none" then
							return ds.EmptyState {
								icon = "laptop",
								title = ui.t("settings.devices.empty_title"),
								body = ui.t("settings.devices.empty_body"),
								size = "sm",
							}
						end
						return ds.Settings.Each(list, device_row, {
							key = function(d: sessions.Device): string
								return d.id
							end,
						})
					end, { w_full = true, enter = { opacity = { 0, 1 }, duration = 120 }, exit = { opacity = 0, duration = 60 }, mode = "wait" }),
				}
			),
			-- The relay's address, last: it is the advanced one, and the
			-- page is about the devices.
			M.relay_section(),
		},
		ds.Dialog {
			open = removing_open,
			title = (function(): string
				return ui.t("settings.devices.remove_title", { name = removing_name:get() }):get()
			end) :: any,
			body = ui.t("settings.devices.remove_body"),
			tone = "danger",
			size = "sm",
			confirm = {
				label = ui.t("settings.devices.remove_confirm"),
				keep_open = true,
				busy = function(): boolean
					return removing_busy:get()
				end,
				on_click = remove,
			},
		},
	}
end

return M
