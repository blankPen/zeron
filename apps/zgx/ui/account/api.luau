-- What setup asks of Zeron once you're signed in: your username, whether
-- one is free, and claiming it. Each is a host call (src/auth.rs) that
-- carries the account's token, so it returns a promise:
-- `:after(on_value, on_error)`, or its `done`, `value` and `error` read by
-- an interface. An error's `message` is a word for what happened (below),
-- and `api.says` turns it into a line.
--
--   api.username()          your username, or nil
--   api.check(name)         { available, reason? = "invalid" | "reserved" | "taken" }
--   api.claim(name)         { username }, the name now yours for good
--
-- What can go wrong: "offline", "signed_out", "taken", "reserved",
-- "invalid", "already_claimed" (one each, for good), "not_ready" (a new
-- account a moment from ready), "rate_limited", "failed".

local M = {}

export type Check = { available: boolean, reason: string? }

function M.username(): any
	return ui.call("account.username")
end

function M.check(name: string): any
	return ui.call("account.check_username", name)
end

function M.claim(name: string): any
	return ui.call("account.claim_username", name)
end

-- The onboarding pages the account has finished, by id.
function M.onboarding(): any
	return ui.call("account.onboarding")
end

-- Records onboarding pages as finished for the account.
function M.onboarded(ids: { string }): any
	return ui.call("account.onboarded", ids)
end

-- The username rules, the server's (edge/src/username.ts): 3 to 20 letters,
-- digits, _ or -, starting with a letter or digit, kept lowercase. Reserved
-- names are the server's to say (`check` answers "reserved").
M.MIN, M.MAX = 3, 20

-- What was typed, as a username is kept: lowercase, no leading @, no
-- spaces round it.
function M.normalise(raw: string): string
	local s = string.lower(raw)
	s = string.gsub(s, "^%s+", "")
	s = string.gsub(s, "%s+$", "")
	s = string.gsub(s, "^@", "")
	return s
end

-- What stands in the way before anyone is asked: "empty", "invalid",
-- "start", "short", "long"; or nothing.
function M.problem(u: string): string?
	if u == "" then
		return "empty"
	elseif string.find(u, "[^%w_%-]") then
		return "invalid"
	elseif not string.find(u, "^%w") then
		return "start"
	elseif #u < M.MIN then
		return "short"
	elseif #u > M.MAX then
		return "long"
	end
	return nil
end

-- What each failure says, as what happened (its message's key; said in
-- the locale shown, read where it's drawn).
local SAYS: { [string]: string } = {
	offline = "account.api.says.offline",
	signed_out = "account.api.says.signed_out",
	taken = "account.api.says.taken",
	reserved = "account.api.says.reserved",
	invalid = "account.api.says.invalid",
	already_claimed = "account.api.says.already_claimed",
	not_ready = "account.api.says.not_ready",
	rate_limited = "account.api.says.rate_limited",
	failed = "account.api.says.failed",
}

function M.says(word: string?): string
	return ui.t(SAYS[word or "failed"] or SAYS.failed):get()
end

return M
