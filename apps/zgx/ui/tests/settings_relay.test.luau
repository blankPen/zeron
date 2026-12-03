-- Settings → Devices: the relay's address — the one in use, where it came
-- from and whether a relay answers there; a new one checked, kept and said
-- so; and one that answers nothing, or something that isn't a relay,
-- refused. On the shell in ui/shell_fixture.luau, Settings' calls answered
-- by ui/settings_stub.luau.

local PAGE = "#settings-page"
local NAV = "#settings-nav"
local FIELD = `{PAGE} >> role:textbox ~"Relay address"`

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "Devices"`)
	app:frames(30)
	-- (The relay's section is at the page's foot: scrolled to first.)
	app:scroll(PAGE, 300)
	app:frames(10)
	return app
end

local function shows(app: any, text: string): boolean
	return app:tree(PAGE):find(text, 1, true) ~= nil
end

local function asked(app: any, entry: string): boolean
	for _, c in (app:state("settings_stub_calls") :: any) or {} do
		if c == entry then
			return true
		end
	end
	return false
end

test("the relay in use is said, where it came from, and that it answers", function()
	local app = open()
	expect(shows(app, "Relay in use")).to_be(true)
	expect(shows(app, "http://127.0.0.1:27641")).to_be(true)
	-- Nothing is set yet: the default is in use, and said.
	expect(shows(app, "No address is set: the local relay's default is used.")).to_be(true)
	-- The address is only half of it: a relay answers there.
	expect(shows(app, "Connected — pairing and syncing work.")).to_be(true)
end)

test("a new relay address is checked, kept, and said so", function()
	local app = open()
	app:fill(FIELD, "http://relay.example.com")
	app:key("Enter")
	app:frames(10)
	app:click(`{PAGE} >> role:button "Use this address"`)
	app:frames(20)
	expect(asked(app, "settings.relay.set:http://relay.example.com")).to_be(true)
	expect(shows(app, "Saved")).to_be(true)
	expect(shows(app, "http://relay.example.com")).to_be(true)
	expect(shows(app, "Connected — pairing and syncing work.")).to_be(true)
end)

test("a relay address that cannot be used says why", function()
	local app = open()
	app:fill(FIELD, "relay.example.com")
	app:key("Enter")
	app:frames(10)
	app:click(`{PAGE} >> role:button "Use this address"`)
	app:frames(20)
	expect(asked(app, "settings.relay.set:relay.example.com")).to_be(true)
	expect(shows(app, "That address cannot be used")).to_be(true)
	expect(shows(app, "It must be an http or https address, with a host.")).to_be(true)
end)

test("a relay address nothing answers at is not kept", function()
	local app = open()
	app:fill(FIELD, "http://offline.example")
	app:key("Enter")
	app:frames(10)
	app:click(`{PAGE} >> role:button "Use this address"`)
	app:frames(20)
	expect(asked(app, "settings.relay.set:http://offline.example")).to_be(true)
	expect(shows(app, "Nothing answers at that address — not saved.")).to_be(true)
	-- The address in use is the one it was.
	expect(shows(app, "http://127.0.0.1:27641")).to_be(true)
	expect(shows(app, "Saved")).to_be(false)
end)

test("a relay address that is not a relay is not kept", function()
	local app = open()
	app:fill(FIELD, "http://notrelay.example")
	app:key("Enter")
	app:frames(10)
	app:click(`{PAGE} >> role:button "Use this address"`)
	app:frames(20)
	expect(shows(app, "That address isn't a Zeron relay — not saved.")).to_be(true)
	expect(shows(app, "Saved")).to_be(false)
end)

test("a relay check again asks the address it is using", function()
	local app = open()
	local before = #(app:state("settings_stub_calls") :: any)
	app:click(`{PAGE} >> role:button "Check again"`)
	app:frames(20)
	local after = app:state("settings_stub_calls") :: any
	-- (One more question: `settings.relay.get`.)
	expect(#after).to_be(before + 1)
	expect(after[#after]).to_be("settings.relay.get")
end)
