-- Onboarding's state. `step` is plain state, kept across hot reloads, so a
-- save shows the step being worked on; `ZERON_ZGX_STEP` (through the host's
-- `onboarding.start`) picks where a launch starts.

export type Step = "signin" | "appearance" | "username" | "providers" | "done"
export type Path = "signed_in" | "skipped"
export type Appearance = "system" | "dark" | "light"
-- What sign-in was started for: a new account, or one already had.
export type Account = "create" | "existing"
-- Where sign-in stands: not started, waiting on the browser, or failed.
export type SignIn = "ready" | "waiting" | "failed"

local M = {}

-- The two ways through, in order. Signed in: the look, the account's
-- name, and the agents. Without an account: the look and the agents. Both
-- open on sign-in and end on done.
M.PATHS = {
	signed_in = { "signin", "appearance", "username", "providers", "done" },
	skipped = { "signin", "appearance", "providers", "done" },
} :: { [Path]: { Step } }

-- Someone who already had Zeron, first in this interface: the intro, then only
-- their username (if not finished before), once.
M.WELCOME = { "signin", "username", "done" } :: { Step }
M.welcome = ui.shared("onboarding.welcome", false):peek() == true

-- Which steps are pages that are finished once and remembered, and where:
-- an account's on the account (Zeron's `/onboarding`, so another Mac
-- passes over them), a device's on this Mac. Sign-in and done are not
-- pages. A page added later (a "what's new") gets an id of its own, and
-- anyone who finished the others sees only it; a page redesigned to be
-- seen again gets a new id.
export type Scope = "account" | "device"
M.PAGES = {
	appearance = "device",
	username = "account",
	providers = "device",
} :: { [string]: Scope }
-- Pages that announce something (a release's what's new): finishing setup
-- marks them all done, so a new account never meets news of what it's
-- seeing for the first time.
M.NEWS = {} :: { string }

-- The device's pages finished on this Mac.
M.device_done = ui.persist("onboarding_done", {} :: { [string]: boolean })
-- The pages finished before this run (the account's, as Zeron answered at
-- sign-in, and this Mac's): the run opens on the first one left. They stay
-- in the path, so Back and Continue go through every step in order from
-- there, and the dots don't move. Taken once, as the run starts.
M.passed = ui.state("passed", {} :: { [string]: boolean })
-- `ZERON_ZGX_REPLAY`: every page, as if none were finished.
M.replay = ui.shared("onboarding.replay", false):peek() == true

local start = ui.shared("onboarding.start", "signin"):peek() :: Step
M.step = ui.state("step", start)
-- Which way through: signed in (a sign-in, or a session that was kept), or
-- skipped at sign-in.
M.path = ui.state("path", "skipped" :: Path)
-- The account had its username when it signed in: claiming one isn't a
-- step of this run.
M.name_done = ui.state("name_done", false)
-- A username was claimed in this run.
M.claimed = ui.state("claimed", false)

-- Each time a step opens, a visit (screens/visits, as Settings' pages have
-- them): what a step asks Zeron as it opens (its agents, its username) is
-- asked once a visit, not again as a hot reload builds the step again. An
-- answer a step waits for (its username) is asked until answered in this
-- visit.
local visits = require("@app/screens/visits").new("onboarding", function(): string?
	return M.step:get()
end)
M.visit = visits.visit
M.once_a_visit = visits.once
M.ask_until_answered = visits.ask_until_answered
M.answered = visits.answered
M.answer = visits.answer
M.account = ui.state("account", "create" :: Account)
M.signin = ui.state("signin", "ready" :: SignIn)
M.appearance = ui.persist("appearance", "system" :: Appearance)

-- The way through this run takes.
local function way(): { Step }
	local path = M.path:get()
	return if M.welcome and path == "signed_in" then M.WELCOME else M.PATHS[path]
end

-- The active path's steps, less the ones this run passes over.
function M.order(): { Step }
	local order = way()
	local name_done = M.name_done:get()
	local out: { Step } = {}
	for _, s in order do
		if not (name_done and s == "username") then
			table.insert(out, s)
		end
	end
	return out
end

-- Where a step stands among the numbered ones (all but sign-in; done is
-- the last), and how many there are: the dots. Every step of the way through counts,
-- the ones passed over in this run too (a username already had, pages finished
-- before), so the dots stay put as the run learns about the account. Nil for
-- an unnumbered step.
function M.position(step: Step): (number?, number)
	local n: number? = nil
	local count = 0
	for _, s in way() do
		if s ~= "signin" then
			count += 1
			if s == step then
				n = count
			end
		end
	end
	return n, count
end

return M
