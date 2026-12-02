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

function M.screen(props: Props?): Node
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

return M
