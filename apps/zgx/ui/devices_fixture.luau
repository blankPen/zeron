-- Settings → Devices on its own, for tests/pairing_settings.rs: the shell's
-- fixture doesn't load the real Settings pages, so the pairing section is
-- mounted here (hidden or shown by the engine's `settings.engine` answers,
-- which the test stubs).
local ds = require("@ds")
ds.setup()
local sessions = require("@account/sessions")

-- One other device, so the page's list has a row to build.
sessions.devices:set({
	{ id = "fixture-mac", name = "Test Mac", platform = "macos", here = true, online = true },
	{ id = "fixture-phone", name = "Test Phone", platform = "ios", here = false, seen = 1 },
})

return ui.component(function(): Node
	return require("@app/screens/settings/devices").view()
end)({})
