-- Settings → Devices: the relay's address — the one in use and where it
-- came from, a new one kept and said so, and one that cannot be used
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

test("the relay in use is said, and where it came from", function()
	local app = open()
	expect(shows(app, "Relay in use")).to_be(true)
	expect(shows(app, "http://127.0.0.1:27641")).to_be(true)
	-- Nothing is set yet: the default is in use, and said.
	expect(shows(app, "No address is set: the local relay's default is used.")).to_be(true)
end)

test("a new relay address is kept, and said so", function()
	local app = open()
	app:fill(FIELD, "http://relay.example.com")
	app:key("Enter")
	app:frames(10)
	app:click(`{PAGE} >> role:button "Use this address"`)
	app:frames(20)
	expect(asked(app, "settings.relay.set:http://relay.example.com")).to_be(true)
	expect(shows(app, "Saved")).to_be(true)
	expect(shows(app, "http://relay.example.com")).to_be(true)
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
