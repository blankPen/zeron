-- Setup's first screen for someone signed out: the way to an account, or on
-- without one. A welcome opens it (Welcome to Zeron, two lines at display
-- size), two lines say what an account gives, and the footer is setup's:
-- I already have an account at the left; Skip for now, then the pill that
-- opens the browser, at the right. One left edge of ink for the title, the
-- lines and that label: the window's inset and a ghost pill's pad in.
--
-- While the intro hands over (`onboarding.arrived`, the host's, false), the
-- intro draws a copy of this screen over the window, and both must show the
-- same frame.
--
-- The gallery's Sign in example draws this screen, with the states sign-in
-- can be in (waiting on the browser, failed).

local ds = require("@ds")
local Onboarding = ds.Onboarding
local auth = require("@account/auth")

local M = {}

-- The words: the welcome, and what an account gives, a line each. The
-- welcome is three words at display size, two lines in the column: broken
-- before "to", so the product's name keeps its preposition and neither line
-- ends on a small word.
-- (Messages: they follow the language chosen.)
local TITLE = ui.t("onboarding.signin.title")
local LINES = {
	ui.t("onboarding.signin.lines.phone"),
	ui.t("onboarding.signin.lines.machines"),
}

-- The words' column, no narrower than the title's widest word at display
-- size ("Welcome" at 170): a word never breaks inside itself; and no wider
-- than a measure of its own.
local WORD, MEASURE = 184, 300

export type Props = {
	-- What the state says: "ready", "waiting" (on the browser) or "failed".
	status: State<string>?,
	on_create: (() -> ())?,
	on_existing: (() -> ())?,
	-- Gives up waiting on the browser: the quiet left action reads Cancel
	-- while it waits.
	on_cancel: (() -> ())?,
	on_skip: (() -> ())?,
	-- Why the last sign-in didn't finish, as a line (failed only).
	says: (() -> string?)?,
}

-- Seconds left on a code or a claim, as a line ("9:42").
local function left(expires: number?, now: number): string
	if not expires then
		return ""
	end
	local remaining = math.max(0, expires - now)
	return string.format("%d:%02d", math.floor(remaining / 60), remaining % 60)
end

-- What a claim the other device is waiting on to approve says.
local function waiting_line(claim: auth.PairingClaim?, now: number): string
	if not claim then
		return ""
	end
	return ui.t("onboarding.pairing.waiting", { left = left(claim.expiresAt, now) }):get()
end

-- A claim this device decides on: the other device's name, and Approve/Reject.
-- A row factory for `ds.Settings.Each`: the list is drawn from its state, so a
-- claim coming in or decided rebuilds only its row.
local function claim_row(resolve: (string, boolean) -> ())
	return function(_claim: any, _i: number, claim: State<auth.PairingPending>): Node
		local c = claim:get()
		return ds.Settings.Row {
			icon = "smartphone",
			label = c.name,
			description = string.sub(c.deviceId, 1, 8),
			truncate = true,
			control = ui.row {
				gap = "$space.2",
				items = "center",
				ds.Button {
					ui.t("onboarding.pairing.reject"),
					size = "sm",
					tone = "ghost",
					on_click = function()
						resolve(c.claimId, false)
					end,
				},
				ds.Button {
					ui.t("onboarding.pairing.approve"),
					size = "sm",
					tone = "primary",
					on_click = function()
						resolve(c.claimId, true)
					end,
				},
			},
		}
	end
end

-- Pairing's screen: the way in for a paired-device installation
-- (`docs/plans/2026-12-02-device-pairing.md`). Two ways, either way round:
-- show this device's code and decide the claims it brings, or enter another
-- device's code and wait for it to approve. Paired, the engine's session
-- arrives and setup moves on as after any sign-in.
local function pairing_screen(p: Props): Node
	local code = ui.use_state(nil :: auth.PairingCodeView?)
	local claim = ui.use_state(nil :: auth.PairingClaim?)
	local pending = ui.use_state({} :: { auth.PairingPending })
	local error = ui.use_state("")
	local busy = ui.use_state(false)
	local join = ui.use_state("")
	local now = ui.use_state(os.time())

	local function fail(word: string)
		ui.batch(function()
			busy:set(false)
			error:set(if word == "offline"
				then ui.t("onboarding.pairing.offline"):get()
				else ui.t("onboarding.pairing.failed"):get())
		end)
	end

	local function asking(): boolean
		return code:get() ~= nil or claim:get() ~= nil
	end

	local function awaiting_claims(): boolean
		return code:get() ~= nil
	end

	local function refresh(claims_too: boolean?)
		-- `PairingStatus` is what collects a wrapped key another device
		-- delivered; the engine announces the group as soon as it adopts it,
		-- so setup moves on by itself.
		auth.pairing_status(function()
			now:set(os.time())
		end, function() end)
		-- (A code just made is asked for by the caller: its state has only
		-- just been set, when this runs.)
		if claims_too or awaiting_claims() then
			auth.pairing_pending(function(list)
				pending:set(list)
			end, function() end)
		end
	end

	ui.every(2000, function()
		if auth.pairing:peek() then
			refresh()
		end
		return true
	end)

	local function make_code()
		if busy:get() then
			return
		end
		busy:set(true)
		auth.pairing_code(function(view)
			ui.batch(function()
				busy:set(false)
				code:set(view)
				error:set("")
				now:set(os.time())
			end)
			refresh(true)
		end, fail)
	end

	local function join_code()
		local text = string.gsub((join:get() :: string), "%s+", "")
		if text == "" or busy:get() then
			return
		end
		busy:set(true)
		auth.pairing_claim(text, function(view)
			ui.batch(function()
				busy:set(false)
				join:set("")
				claim:set(view)
				error:set("")
				now:set(os.time())
			end)
			refresh()
		end, fail)
	end

	local function resolve(claim_id: string, approve: boolean)
		if busy:get() then
			return
		end
		busy:set(true)
		local function done()
			ui.batch(function()
				busy:set(false)
				error:set("")
				local list = table.clone(pending:peek())
				for i, c in list do
					if c.claimId == claim_id then
						table.remove(list, i)
						break
					end
				end
				pending:set(list)
			end)
			refresh()
		end
		if approve then
			auth.pairing_approve(claim_id, done, fail)
		else
			auth.pairing_reject(claim_id, done, fail)
		end
	end

	-- The claims waiting on this device's decision (a code shown), and this
	-- device's own code.
	local function code_line(): string
		return (code:get() or {}).code or ""
	end

	local function code_left(): string
		return left((code:get() or {}).expiresAt, now:get())
	end

	return Onboarding.Step {
		center = true,
		lead = ui.show(function(): boolean
			return asking()
		end, Onboarding.Quiet {
			label = ui.t("common.cancel") :: any,
			on_click = function()
				ui.batch(function()
					code:set(nil)
					claim:set(nil)
					pending:set({})
					error:set("")
				end)
			end,
		}),
		aside = Onboarding.Quiet { label = ui.t("onboarding.skip_for_now") :: any, on_click = p.on_skip },
		continue = {
			label = function()
				if busy:get() then
					return ui.t("onboarding.pairing.working"):get()
				end
				if code:get() ~= nil then
					return ui.t("onboarding.pairing.hide_code"):get()
				end
				return ui.t("onboarding.pairing.show"):get()
			end,
			disabled = busy,
			on_click = function()
				if code:get() ~= nil then
					code:set(nil)
					pending:set({})
				else
					make_code()
				end
			end,
		},
		ui.column {
			w_full = true,
			grow = 1,
			min_h = 0,
			items = "start",
			justify = "center",
			ui.column {
				gap = "$space.4",
				w = math.min(MEASURE + 120, 680 - 2 * (ui.theme.get("space.6") :: number)),
				ds.Text { ui.t("onboarding.pairing.title"), style = "display", heading = 1, wrap = true },
				ui.text {
					ui.t("onboarding.pairing.line"),
					text_size = "$font.size.lg",
					line_height = "$font.line.lg",
					color = "$text.secondary",
					wrap = true,
				},
				ui.show(function(): boolean
					return code:get() ~= nil
				end, ui.column {
					w_full = true,
					gap = "$space.2",
					-- The picture to scan: a pairing code is far too long to
					-- read out or to type.
					ui.div {
						w_full = true,
						items = "center",
						justify = "center",
						ui.svg {
							src = function(): string
								local svg = (code:get() or {}).qrSvg or ""
								return if svg ~= "" then "code:" .. svg else ""
							end,
							w = 200,
							h = 200,
							shrink = 0,
							label = ui.t("onboarding.pairing.qr_label"),
						},
					},
					ui.text {
						ui.t("onboarding.pairing.qr_hint"),
						text_size = "$font.size.sm",
						line_height = "$font.line.sm",
						color = "$text.secondary",
						wrap = true,
					},
					ui.row {
						w_full = true,
						items = "center",
						gap = "$space.2",
						ui.text {
							code_line,
							font = "$font.mono",
							text_size = "$font.size.md",
							line_height = "$font.line.md",
							color = "$text.primary",
							selectable = true,
							grow = 1,
							min_w = 0,
						},
						ui.text {
							code_left,
							font = "$font.mono",
							text_size = "$font.size.xs",
							line_height = "$font.line.xs",
							color = "$text.tertiary",
						},
					},
					ui.text {
						ui.t("onboarding.pairing.code_hint"),
						text_size = "$font.size.sm",
						line_height = "$font.line.sm",
						color = "$text.secondary",
						wrap = true,
					},
					ds.Settings.Each(pending, claim_row(resolve), {
						key = function(c: any): string
							return c.claimId
						end,
					}),
				}),
				ui.show(function(): boolean
					return claim:get() ~= nil
				end, ui.text {
					function(): string
						return waiting_line(claim:get(), now:get())
					end,
					text_size = "$font.size.md",
					line_height = "$font.line.md",
					color = "$text.secondary",
					wrap = true,
				}),
				ui.show(function(): boolean
					return claim:get() == nil and code:get() == nil
				end, ui.column {
					w_full = true,
					gap = "$space.2",
					ds.TextField {
						id = "pairing-join",
						value = join,
						name = ui.t("onboarding.pairing.enter"),
						placeholder = "ABCD-EFGH-…",
						w_full = true,
						disabled = busy,
						on_commit = function(text: string)
							join:set(text)
						end,
					},
					ds.Button {
						ui.t("onboarding.pairing.pair"),
						size = "sm",
						tone = "primary",
						self = "start",
						disabled = busy,
						on_click = join_code,
					},
				}),
				ui.show(function(): boolean
					return error:get() ~= ""
				end, ui.text {
					function(): string
						return error:get()
					end,
					text_size = "$font.size.sm",
					line_height = "$font.line.sm",
					color = "$zeron.tone.danger.ink",
					wrap = true,
				}),
			},
		},
	}
end

function M.browser_screen(props: Props?): Node
	local p: Props = props or {}
	local status = p.status or ui.state("signin_status", "ready")
	-- What the state says, under the lines: nothing while ready.
	local function said(): string
		local s = status:get()
		if s == "waiting" then
			return ui.t("onboarding.signin.waiting"):get()
		elseif s == "failed" then
			return (if p.says then p.says() else nil) or ui.t("onboarding.signin.failed"):get()
		end
		return ""
	end
	local lines: { Node } = {}
	for _, l in LINES do
		table.insert(lines, ui.text { l, text_size = "$font.size.lg", line_height = "$font.line.lg", color = "$text.secondary", wrap = true })
	end
	-- One left edge for everything on the page: the title's ink, each
	-- line's and the footer label's start on the same column. No optical
	-- offsets: the user's rule.
	-- The status line hangs under the lines, out of the flow: the block the
	-- room centres is the title and the lines, and the line comes and goes
	-- without moving them.
	local gap = ui.theme.get("space.5") :: number
	local line_h = ui.theme.get("font.line.md") :: number
	local words = ui.column {
		id = "copy",
		relative = true,
		grow = 1,
		min_w = WORD,
		max_w = MEASURE,
		ml = "$space.4",
		gap = "$space.5",
		ds.Text { TITLE, style = "display", heading = 1, wrap = true },
		ui.column { w_full = true, gap = "$space.2", table.unpack(lines) },
		ui.text {
			said,
			absolute = true,
			left = 0,
			bottom = -(gap + line_h),
			h = line_h,
			text_size = "$font.size.md",
			line_height = "$font.line.md",
			color = function()
				return if status:get() == "failed" then "$zeron.tone.danger.ink" else "$text.secondary"
			end,
		},
	}
	-- The words' own inset, past the window's: the footer's ghost pill
	-- stands on the window's inset and its words start a pad in, so the
	-- title and the lines start there too (one left edge of ink).
	local pad = ui.theme.get("space.4") :: number
	return Onboarding.Step {
		center = true,
		-- (Each ghost pill's words stand on the window's inset plus its pad,
		-- its wash hanging out past it: the lines' edge and the label's are
		-- one.)
		lead = Onboarding.Quiet {
			label = function()
				return if status:get() == "waiting" then ui.t("common.cancel"):get() else ui.t("onboarding.signin.have_account"):get()
			end,
			on_click = function()
				local go = if status:peek() == "waiting" then p.on_cancel else p.on_existing
				if go then
					go()
				end
			end,
		},
		aside = Onboarding.Quiet { label = ui.t("onboarding.skip_for_now") :: any, on_click = p.on_skip },
		continue = {
			label = function()
				local s = status:get()
				return if s == "waiting"
					then ui.t("onboarding.signin.waiting_browser"):get()
					elseif s == "failed" then ui.t("onboarding.try_again"):get()
					else ui.t("onboarding.signin.create"):get()
			end,
			disabled = function()
				return status:get() == "waiting"
			end,
			on_click = p.on_create,
		},
		-- The words, centred in the screen's room (between the header's slot
		-- and the footer).
		ui.column {
			w_full = true,
			grow = 1,
			min_h = 0,
			items = "start",
			justify = "center",
			ui.row {
				id = "words",
				w = math.min(MEASURE + pad, 680 - 2 * (ui.theme.get("space.6") :: number)),
				items = "center",
				words,
			},
		},
	}
end

-- The two ways in, kept as components so each holds its own state as the
-- account changes under it (and a hot reload keeps it).
local Pairing = ui.component(function(p: Props): Node
	return pairing_screen(p)
end)
local Browser = ui.component(function(p: Props): Node
	return M.browser_screen(p)
end)

-- The screen the account's identity picks: a pairing installation pairs with
-- another device; one that runs accounts opens the browser.
function M.screen(props: Props?): Node
	local p: Props = props or {}
	return ui.column {
		w_full = true,
		grow = 1,
		ui.show(function(): boolean
			return auth.pairing:get()
		end, Pairing(p)),
		ui.show(function(): boolean
			return not auth.pairing:get()
		end, Browser(p)),
	}
end

return M
