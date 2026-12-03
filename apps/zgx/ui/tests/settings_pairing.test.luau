-- Settings → Devices: this device's pairing — the name the group's other
-- devices see, renamed where the row stands (the relay keeps it), and the
-- relay's own state as a mark beside its address, not a row of its own. On
-- the shell in ui/shell_fixture.luau, Settings' calls answered by
-- ui/settings_stub.luau.

local PAGE = "#settings-page"
local NAV = "#settings-nav"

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

test("this device's name is renamed where it stands, and the relay is told", function()
	local app = open()
	-- The pairing section says which device this is, and how it is paired.
	expect(shows(app, "This device")).to_be(true)
	expect(shows(app, "Ada's Mac")).to_be(true)

	-- Renamed in place: the field stands where the name was.
	app:click(`{PAGE} >> role:button "Rename"`)
	app:frames(10)
	expect(app:has(`{PAGE} >> "Name for this device"`)).to_be(true)
	app:fill(`{PAGE} >> "Name for this device"`, "Ada's Studio")
	app:key("Enter")
	app:frames(20)

	-- The relay keeps the name: it is what the group's other devices read.
	expect(asked(app, "settings.engine:PairingSetName:Ada's Studio")).to_be(true)
	expect(shows(app, "Ada's Studio")).to_be(true)
end)

test("a rename that is not wanted asks nothing", function()
	local app = open()
	app:click(`{PAGE} >> role:button "Rename"`)
	app:frames(10)
	app:fill(`{PAGE} >> "Name for this device"`, "nope")
	app:key("Escape")
	app:frames(10)
	expect(app:has(`{PAGE} >> "Name for this device"`)).to_be(false)
	expect(asked(app, "settings.engine:PairingSetName:nope")).to_be(false)
	expect(shows(app, "nope")).to_be(false)
end)

test("the relay's state is said under its address, in no row of its own", function()
	local app = open()
	-- A relay answers there: said.
	expect(shows(app, "Connected — pairing and syncing work.")).to_be(true)
	-- (The old row of its own is gone: the mark beside the address says it.)
	expect(shows(app, "Connection")).to_be(false)
end)

test("the code is a picture to scan, and the words to copy", function()
	local app = open()
	-- The code is minted on demand.
	app:click(`{PAGE} >> role:button "Show code"`)
	app:frames(20)

	-- It is drawn: a pairing code is far too long to read out.
	expect(app:has(`{PAGE} >> role:img "Pairing code to scan"`)).to_be(true)
	-- The words are there too, to copy.
	expect(app:has(`{PAGE} >> ~"abcde-fghij"`)).to_be(true)
	expect(app:has(`{PAGE} >> role:button "Copy code"`)).to_be(true)
end)
