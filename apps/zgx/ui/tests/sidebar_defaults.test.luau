-- What the sidebar opens with before anyone changes it: Activity; turned
-- off, one flat list of cards (no project tree), last updated first, no
-- empty projects, the cards' rows (not compact ones), no archived chats,
-- each row's agent and project icon.

test("the sidebar opens with Activity, and with Activity off a flat list of cards", function()
	local app = mount("sidebar_defaults_fixture.luau")
	app:frames(2)
	local seen = app:state("sidebar_defaults")
	expect(seen.activity).to_be(true)
	expect(seen.organize).to_be("")
	expect(seen.sort).to_be("updated")
	expect(seen.empty_projects).to_be(false)
	expect(seen.compact).to_be(false)
	expect(seen.archived).to_be(false)
	expect(seen.harness).to_be(true)
	expect(seen.project_icon).to_be(true)
end)
