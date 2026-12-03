-- Pictures added to a new chat: each rides with the chat's first message,
-- whether they were picked from outside (the composer's "Attach") or
-- dropped on it, and nothing about them stops the send.

local BOX = 'role:textbox "Message"'

local function settle(app: any)
	app:frames(30)
end

local function calls(app: any): string
	return app:state("calls") or ""
end

local function new_chat(app: any)
	app:resize(900, 700)
	app:command("go_home")
	settle(app)
end

test("pictures picked into a new chat go with its first message", function()
	local app = mount("chat_fixture.luau")
	new_chat(app)
	app:command("pick_pictures")
	settle(app)
	expect(app:error()).to_be(nil)
	app:type(BOX, "look at these")
	settle(app)
	app:key("Enter")
	settle(app)
	expect(app:error()).to_be(nil)
	local said = calls(app)
	expect(said).to_contain("att:assets/pictures/circles.png|upload")
	expect(said).to_contain("att:assets/pictures/tiny.png|upload")
	expect(said).to_contain("att:assets/pictures/wide.png|upload")
end)

test("pictures dropped into a new chat go with its first message", function()
	local app = mount("chat_fixture.luau")
	new_chat(app)
	app:command("drop_three_pictures")
	settle(app)
	expect(app:error()).to_be(nil)
	app:type(BOX, "look at these")
	settle(app)
	app:key("Enter")
	settle(app)
	expect(app:error()).to_be(nil)
	local said = calls(app)
	expect(said).to_contain("att:assets/pictures/circles.png|upload")
	expect(said).to_contain("att:assets/pictures/tiny.png|upload")
	expect(said).to_contain("att:assets/pictures/wide.png|upload")
end)

-- A first message that doesn't go (an engine that refuses it) loses nothing:
-- the words and the pictures are back on the new chat's composer, to send
-- again, and the composer says it didn't send (rather than going quiet with
-- the draft gone).
test("a new chat's first message that doesn't go keeps its words and pictures", function()
	local app = mount("chat_fixture.luau")
	new_chat(app)
	app:command("send_fails")
	app:command("pick_pictures")
	settle(app)
	app:type(BOX, "look at these")
	settle(app)
	expect(app:state("chat.composer.text")).to_be("look at these")
	app:key("Enter")
	settle(app)
	expect(app:error()).to_be(nil)
	-- (Each picture back as its chip, and the words back in the draft.)
	expect(#(app:state("chat.composer.cargo") or {})).to_be(3)
	expect(app:state("chat.composer.text")).to_be("look at these")
	expect(app:tree()).to_contain("look at these")
	-- (Said: not a send that quietly went nowhere.)
	expect(app:tree()).to_contain("Your message didn't send")
end)
