-- Settings → Account (id `profile`): your name, your title and your photo,
-- and your username (the name plugins credit). Your name is the account's
-- (`PATCH /auth/me`), your title and your photo the edge's
-- (`PATCH /auth/me {title}`, `PUT /auth/me/photo`: a square you place in a
-- picture of yours, shown everywhere your face is). Deleting the account is
-- the last row, behind typing your address. Under who you are, your
-- account: whom you're signed in as, the computers your sessions sync
-- across, and signing out (out of plugins' reach: it ends the engine's
-- session and opens setup again). Settings' old Account page is this one
-- now: `settings/account` lands here, on the account's rows.

local host = require("@app/screens/settings/host")
local ds = require("@ds")
local auth = require("@account/auth")
local sessions = require("@account/sessions")
local store = require("@app/screens/settings/store")
local search = require("@app/screens/settings/search")
local visits = require("@app/screens/settings/visits")

local M = {}

M.ID = "profile"
-- (Its id stays `profile`: the sidebar foot's you opens and selects it.)
M.TITLE = "Account"

search.index(M.ID, ui.t("settings.profile.title"), ui.t("settings.profile.terms"), {
	{ key = "photo", title = ui.t("settings.profile.photo.label"), terms = ui.t("settings.profile.photo.terms") },
	{ key = "name", title = ui.t("settings.profile.name.label"), terms = ui.t("settings.profile.name.terms") },
	{ key = "title", title = ui.t("settings.profile.job_title.label"), terms = ui.t("settings.profile.job_title.terms") },
	{ key = "username", title = ui.t("settings.profile.username.label"), terms = ui.t("settings.profile.username.terms") },
	{ key = "email", title = ui.t("settings.profile.email.label"), terms = ui.t("settings.profile.email.terms") },
	{ key = "devices", title = ui.t("settings.profile.devices.label"), terms = ui.t("settings.profile.devices.terms") },
	{ key = "signing_keys", title = ui.t("settings.profile.keys.label"), terms = ui.t("settings.profile.keys.terms") },
	{ key = "sign_out", title = ui.t("settings.profile.sign_out.label"), terms = ui.t("settings.profile.sign_out.terms") },
	{ key = "delete_account", title = ui.t("settings.profile.delete.label"), terms = ui.t("settings.profile.delete.terms") },
})

local toast = require("@ds/toast")
local signing_keys = require("@app/screens/settings/signing_keys")
local function toast_failed(title: string, body: string)
	toast.show { title = title, body = body, tone = "danger" }
end

-- Signing out, once asked (the row holds still while it goes).
local leaving = ui.state("settings_signing_out", false)
local confirming = ui.state("settings_sign_out_confirm", false)
local function sign_out()
	if leaving:peek() then
		return
	end
	leaving:set(true)
	auth.sign_out(function()
		store.forget()
		leaving:set(false)
		-- (The shell may ask too, as it sees this window signed out: the host opens
		-- setup once a window.)
		host.invoke("app.onboard")
	end)
end

-- The name being typed, and whether it's been touched since it was loaded
-- (until then it follows the account's).
local draft = ui.state("settings_name_draft", "")
local touched = ui.state("settings_name_touched", false)
local saving = ui.state("settings_name_saving", false)

local function name_of(me: store.Me?, u: auth.User?): string
	if me and me.name and me.name ~= "" then
		return me.name
	end
	return if u and u.first_name then u.first_name else ""
end
local function saved_name(): string
	return name_of(store.me:get(), auth.user:get())
end

-- Untouched, the field follows the account's name; typed in, it's yours
-- until saved.
ui.effect(function()
	local n = saved_name()
	if not touched:peek() and draft:peek() ~= n then
		draft:set(n)
	end
end)
ui.effect(function()
	local d = draft:get()
	if d ~= name_of(store.me:peek(), auth.user:peek()) and not touched:peek() then
		touched:set(true)
	end
end)

local function name_error(): string?
	if not touched:get() then
		return nil
	end
	local n = draft:get()
	if not string.match(n, "%S") then
		return ui.t("settings.profile.name.empty"):get()
	elseif #n > 80 then
		return ui.t("settings.profile.name.too_long"):get()
	end
	return nil
end

-- Your title, typed the same way: it follows the account's until touched.
local title_draft = ui.state("settings_title_draft", "")
local title_touched = ui.state("settings_title_touched", false)
local function saved_title(): string
	local me = store.me:get()
	return if me and me.title then me.title else ""
end
ui.effect(function()
	local t = saved_title()
	if not title_touched:peek() and title_draft:peek() ~= t then
		title_draft:set(t)
	end
end)
ui.effect(function()
	local d = title_draft:get()
	local me = store.me:peek()
	if d ~= (if me and me.title then me.title else "") and not title_touched:peek() then
		title_touched:set(true)
	end
end)
local function title_error(): string?
	return if #(string.match(title_draft:get(), "^%s*(.-)%s*$") or "") > 80 then ui.t("settings.profile.job_title.too_long"):get() else nil
end

local function trimmed(s: string): string
	return string.match(s, "^%s*(.-)%s*$") or ""
end
local function name_changed(): boolean
	return trimmed(draft:get()) ~= saved_name()
end
local function title_changed(): boolean
	return trimmed(title_draft:get()) ~= saved_title()
end
local function changed(): boolean
	return name_changed() or title_changed()
end

local function save()
	if saving:peek() or name_error() or title_error() or not changed() then
		return
	end
	saving:set(true)
	-- Each that changed; saved once all have answered.
	local waiting = 0
	local function one(was_touched: State<boolean>): (ok: boolean) -> ()
		waiting += 1
		return function(ok: boolean)
			waiting -= 1
			if ok then
				was_touched:set(false)
			end
			if waiting == 0 then
				saving:set(false)
			end
		end
	end
	local name_done = if name_changed() then one(touched) else nil
	local title_done = if title_changed() then one(title_touched) else nil
	if name_done then
		store.rename(trimmed(draft:peek()), name_done)
	end
	if title_done then
		store.set_title(trimmed(title_draft:peek()), title_done)
	end
end

-- Your photo: a picture of yours, the square of it you place (dragged,
-- zoomed) in a circle `VIEW` wide, cut by the host and kept by the edge.
-- Where the square is: its centre in the picture (0 to 1 each way), and how
-- far in (1: the picture's short side fills the circle).
local VIEW = 240
local cropping = ui.state("settings_photo_cropping", false)
local crop_path = ui.state("settings_photo_path", "")
local crop_px = ui.state("settings_photo_px", { w = 1, h = 1 })
local zoom = ui.state("settings_photo_zoom", 1)
local centre = ui.state("settings_photo_centre", { x = 0.5, y = 0.5 })
local uploading = ui.state("settings_photo_uploading", false)

-- Points one of the picture's pixels takes in the circle (tracked).
local function scale(): number
	local px = crop_px:get()
	return VIEW * zoom:get() / math.max(1, math.min(px.w, px.h))
end
-- A centre moved back to where the picture still fills the circle.
local function placed(x: number, y: number): (number, number)
	local px = crop_px:peek()
	local k = VIEW * zoom:peek() / math.max(1, math.min(px.w, px.h))
	local hx = VIEW / (2 * px.w * k)
	local hy = VIEW / (2 * px.h * k)
	return math.clamp(x, hx, 1 - hx), math.clamp(y, hy, 1 - hy)
end
local function settle()
	local c = centre:peek()
	local x, y = placed(c.x, c.y)
	centre:set({ x = x, y = y })
end
-- The square as the host cuts it: its corner and side, in pixels.
function M.crop(): { x: number, y: number, side: number }
	local px, c = crop_px:peek(), centre:peek()
	local side = math.max(1, math.min(px.w, px.h)) / zoom:peek()
	return { x = c.x * px.w - side / 2, y = c.y * px.h - side / 2, side = side }
end

local function choose_photo()
	host.open_files({
		title = ui.t("settings.profile.photo.choose"):get(),
		filters = { { ui.t("settings.profile.photo.images"):get(), { "png", "jpg", "jpeg" } } },
	}):after(function(files: { File })
		local f = files[1]
		if not f then
			return
		end
		host.call("account.photo_size", { path = f.path }):after(function(size: any)
			ui.batch(function()
				crop_path:set(f.path)
				crop_px:set({ w = size.w, h = size.h })
				zoom:set(1)
				centre:set({ x = 0.5, y = 0.5 })
				cropping:set(true)
			end)
		end, function()
			toast_failed(ui.t("settings.profile.photo.open_failed"):get(), ui.t("settings.profile.photo.open_failed_body"):get())
		end)
	end)
end

local function use_photo()
	if uploading:peek() then
		return
	end
	uploading:set(true)
	store.set_photo(crop_path:peek(), M.crop(), function(ok: boolean)
		uploading:set(false)
		if ok then
			cropping:set(false)
		end
	end)
end

-- The circle: the picture under it, dragged to place and zoomed with the
-- slider (or the wheel).
local function cropper(): Node
	local from: { x: number, y: number, cx: number, cy: number }? = nil
	return ui.column {
		w_full = true,
		items = "center",
		gap = "$space.4",
		ui.div {
			id = "photo-crop",
			w = VIEW,
			h = VIEW,
			shrink = 0,
			relative = true,
			rounded = "$radius.full",
			overflow = "hidden",
			bg = "$zeron.secondary.bg",
			cursor = "grab",
			role = "img",
			label = ui.t("settings.profile.photo.preview"),
			on_press = function(e: PointerEvent)
				local c = centre:peek()
				from = { x = e.x, y = e.y, cx = c.x, cy = c.y }
			end,
			on_pointer_move = function(e: PointerEvent)
				local f = from
				if not f then
					return
				end
				local px = crop_px:peek()
				local k = VIEW * zoom:peek() / math.max(1, math.min(px.w, px.h))
				local x, y = placed(f.cx - (e.x - f.x) / (px.w * k), f.cy - (e.y - f.y) / (px.h * k))
				centre:set({ x = x, y = y })
			end,
			on_release = function()
				from = nil
			end,
			on_wheel = function(e: any): boolean
				zoom:set(math.clamp(zoom:peek() - (e.dy or 0) * 0.005, 1, 4))
				settle()
				return true
			end,
			ui.image {
				src = function(): string
					return crop_path:get()
				end,
				absolute = true,
				left = function(): number
					return VIEW / 2 - centre:get().x * crop_px:get().w * scale()
				end,
				top = function(): number
					return VIEW / 2 - centre:get().y * crop_px:get().h * scale()
				end,
				w = function(): number
					return crop_px:get().w * scale()
				end,
				h = function(): number
					return crop_px:get().h * scale()
				end,
				aria_hidden = true,
			},
		},
		ds.Slider { value = zoom, min = 1, max = 4, step = 0.01, label = ui.t("settings.profile.photo.zoom"), w = VIEW, on_change = settle },
	}
end

-- Deleting the account: the dialog's word to type is your address.
local deleting = ui.state("settings_deleting_account", false)
local delete_busy = ui.state("settings_delete_busy", false)
-- Waiting for you to sign in again in the browser: only just after
-- signing in can the account be deleted (no agent on this Mac can).
local delete_signing_in = ui.state("settings_delete_signing_in", false)
local function delete_account(email: string)
	if delete_busy:peek() then
		return
	end
	delete_busy:set(true)
	store.delete_account(email, function(word: string?)
		delete_signing_in:set(false)
		if word == "cancelled" then
			-- (Closed while signing in: you stopped it; nothing to say.)
			delete_busy:set(false)
			return
		end
		if word then
			delete_busy:set(false)
			deleting:set(false)
			toast_failed(ui.t("settings.profile.delete.failed"):get(), store.says(word))
			return
		end
		-- Gone: signed out here too, and setup opens again.
		auth.sign_out(function()
			store.forget()
			delete_busy:set(false)
			deleting:set(false)
			host.invoke("app.onboard")
		end)
	end, function()
		delete_signing_in:set(true)
	end)
end
-- Closed while waiting for that sign-in (Cancel, Escape): stop waiting.
ui.effect(function()
	if not deleting:get() and delete_signing_in:peek() then
		store.cancel_delete()
	end
end)

-- Your photo's address now ("" none): the profile's, else the one kept.
local function photo(): string
	local me = store.me:get()
	if me and me.avatar then
		return me.avatar
	end
	return store.photo()
end
-- Whether it's one you chose (the edge's), not your sign-in's.
local function own_photo(): boolean
	return string.find(photo(), "/auth/avatars/", 1, true) ~= nil
end

local function row(key: string, props: any): Node
	return search.anchor(key, ds.Settings.Row(props))
end

-- Signed out: the page as it will be, with nothing to fill in. What an
-- account gives, as the rows the page will hold; and the one way in, where
-- Save changes stands (setup, as signing out leaves you).
local function signed_out(): Node
	local function gives(icon: string, label: Message, description: Message): Node
		return ds.Settings.Row { icon = icon :: any, label = label, description = description }
	end
	return ds.Settings.Page {
		title = ui.t("settings.profile.title"),
		description = ui.t("settings.profile.signed_out.description"),
		ds.Settings.Section {
			ds.Settings.Group {
				gives("user-rounded", ui.t("settings.profile.signed_out.name"), ui.t("settings.profile.signed_out.name_description")),
				gives("smartphone", ui.t("settings.profile.signed_out.sessions"), ui.t("settings.profile.signed_out.sessions_description")),
			},
			ui.row {
				w_full = true,
				justify = "end",
				pt = "$space.2",
				ds.Button {
					ui.t("settings.profile.signed_out.sign_in"),
					on_click = function()
						host.invoke("app.onboard")
					end,
				},
			},
		},
	}
end

local device_icon = require("@app/screens/settings/devices").icon

function M.view(): Node
	visits.once("profile", function()
		store.load_me()
		store.load_username()
		if auth.signed_in:peek() then
			signing_keys.load(true)
		end
	end)
	-- Where you're signed in: the account's computers.
	local devices = ui.computed(function(): { sessions.Device }
		return sessions.computers(sessions.devices:get())
	end)
	return ui.column {
		w_full = true,
		items = "center",
		-- Signed out: nothing to fill in, only the way in.
		ui.show(function(): boolean
			return auth.state:get() == "signed_out" or auth.state:get() == "waiting"
		end, signed_out()),
		ui.show(auth.signed_in, ds.Settings.Page {
				title = ui.t("settings.profile.title"),
				description = ui.t("settings.profile.description"),
				ds.Settings.Section {
					ds.Settings.Group {
						row("photo", {
							label = ui.t("settings.profile.photo.label"),
							-- (Its buttons stay at the end beside it; a line too
							-- long fades instead.)
							truncate = true,
							description = function(): string
								return if own_photo()
									then ui.t("settings.profile.photo.own"):get()
									else ui.t("settings.profile.photo.from_sign_in"):get()
							end,
							-- (Yours: another account signed in is another face, the
							-- one swap; its seed is fixed as it's made.)
							lead = ui.presence(function(): string
								local u = auth.user:get()
								return if u then u.id else "you"
							end, function(seed: string): Node
								return ds.Avatar {
									seed = seed,
									size = 40,
									label = ui.t("settings.profile.photo.avatar"),
									src = function(): string
										return store.photo_file(photo())
									end,
								}
							end),
							control = ui.show(auth.signed_in, ui.row {
								gap = "$space.2",
								items = "center",
								ui.show(own_photo, ds.Button {
									ui.t("common.remove"),
									tone = "ghost",
									size = "sm",
									on_click = function()
										store.set_photo(nil, nil)
									end,
								}),
								ds.Button { ui.t("settings.profile.photo.change"), tone = "secondary", size = "sm", on_click = choose_photo },
							}),
						}),
						row("name", {
							label = ui.t("settings.profile.name.label"),
							description = ui.t("settings.profile.name.description"),
							stacked = true,
							control = ds.TextField {
								value = draft,
								name = ui.t("settings.profile.name.label"),
								w_full = true,
								error = name_error,
								on_commit = function()
									save()
								end,
							},
						}),
						row("title", {
							label = ui.t("settings.profile.job_title.label"),
							description = ui.t("settings.profile.job_title.description"),
							stacked = true,
							control = ds.TextField {
								value = title_draft,
								name = ui.t("settings.profile.job_title.label"),
								placeholder = ui.t("settings.profile.job_title.placeholder"),
								w_full = true,
								error = title_error,
								disabled = function(): boolean
									return not auth.signed_in:get()
								end,
								on_commit = function()
									save()
								end,
							},
						}),
						row("username", {
							label = ui.t("settings.profile.username.label"),
							description = function()
								local u = store.username:get()
								if u then
									return "@" .. u
								end
								return if store.state("username") == "ready" then ui.t("settings.profile.username.not_chosen"):get() else "…"
							end,
						}),
					},
					ui.row {
						w_full = true,
						justify = "end",
						pt = "$space.2",
						ds.Button {
							ui.t("settings.profile.save"),
							busy = saving,
							disabled = function()
								-- (Not while saving: busy shows the spinner, undimmed.)
								return not saving:get() and (name_error() ~= nil or title_error() ~= nil or not changed())
							end,
							on_click = save,
						},
					},
				},
				-- Your account: whom you're signed in as, where your sessions
				-- sync.
				search.anchor(
					"email",
					ds.Settings.Section {
						title = ui.t("settings.profile.email.label"),
						ds.Settings.Group {
							ds.Settings.Row {
								label = function(): string
									local me = store.me:get()
									local u = auth.user:get()
									return (me and me.email) or (u and u.email) or ui.t("settings.profile.email.not_signed_in"):get()
								end,
								private_label = true,
								description = function(): string
									if not auth.signed_in:get() then
										return ui.t("settings.profile.email.local"):get()
									end
									return ui.t("settings.profile.email.sync"):get()
								end,
								icon = "user-rounded",
								truncate = true,
							},
						},
					}
				),
				search.anchor(
					"devices",
					ds.Settings.Section {
						title = ui.t("settings.profile.devices.label"),
						ds.Settings.Each(devices, function(_d: sessions.Device, _i: number, d: State<sessions.Device>): Node
							return ds.Settings.Row {
								label = function()
									return d:get().name
								end,
								description = function()
									local p = d:get().platform
									return if p == "macos" then "macOS" elseif p == "linux" then "Linux" elseif p == "windows" then "Windows" elseif p == "ios" then "iOS" elseif p == "android" then "Android" else p
								end,
								icon = device_icon(d:peek().platform),
								badge = if d:peek().here then ds.Badge { ui.t("settings.profile.devices.this") } else nil,
							}
						end, {
							key = function(d: sessions.Device): string
								return d.id
							end,
						}),
					}
				),
				-- The keys your devices sign what you make with.
				search.anchor("signing_keys", signing_keys.section()),
				-- Signing out, last: out of plugins' reach.
				ui.column {
					hook = false,
					w_full = true,
					search.anchor(
						"sign_out",
						ds.Settings.Section {
							ds.Settings.Group {
								-- (One child: the Group rules between its children, and Delete
								-- account brings its own.)
								ui.column {
									w_full = true,
									ds.Settings.Row {
										label = function(): string
											return if leaving:get()
												then ui.t("settings.profile.sign_out.busy"):get()
												else ui.t("settings.profile.sign_out.label"):get()
										end,
										description = ui.t("settings.profile.sign_out.description"),
										-- (Signed out, the page is the way in instead.)
										danger = true,
										on_click = function()
											if not leaving:peek() then
												confirming:set(true)
											end
										end,
									},
									search.anchor("delete_account", ui.column {
										w_full = true,
										ds.Settings.Rule(),
										ds.Settings.Row {
											label = function(): string
												return if delete_busy:get()
													then ui.t("settings.profile.delete.busy"):get()
													else ui.t("settings.profile.delete.label"):get()
											end,
											description = ui.t("settings.profile.delete.description"),
											danger = true,
											on_click = function()
												if not delete_busy:peek() then
													deleting:set(true)
												end
											end,
										},
									}),
								},
							},
						}
					),
				},
			}),
		ds.Dialog {
			open = confirming,
			title = ui.t("settings.profile.sign_out.confirm_title"),
			body = ui.t("settings.profile.sign_out.confirm_body"),
			tone = "danger",
			confirm = { label = ui.t("settings.profile.sign_out.label"), on_click = sign_out },
		},
		ds.Dialog {
			open = cropping,
			title = ui.t("settings.profile.crop.title"),
			body = ui.t("settings.profile.crop.body"),
			size = "sm",
			confirm = { label = ui.t("settings.profile.crop.confirm"), keep_open = true, on_click = use_photo },
			cropper(),
		},
		-- (The word to type is your address: a new dialog for another
		-- account, the one swap.)
		ui.presence(function(): string
			local me = store.me:get()
			local u = auth.user:get()
			return (me and me.email) or (u and u.email) or ""
		end, function(email: string): Node
			return ds.Dialog {
				open = deleting,
				title = ui.t("settings.profile.delete.confirm_title"),
				body = ui.t("settings.profile.delete.confirm_body"),
				tone = "danger",
				size = "md",
				confirm_text = email,
				confirm = {
					label = ui.t("settings.profile.delete.label"),
					keep_open = true,
					busy = function(): boolean
						return delete_busy:get()
					end,
					on_click = function()
						delete_account(email)
					end,
				},
				-- Signing in again, in the browser, before it goes.
				ui.show(
					delete_signing_in,
					ui.column {
						w_full = true,
						gap = "$space.1",
						ui.text {
							ui.t("settings.profile.delete.step_up.title"),
							text_size = "$font.size.md",
							line_height = 20,
							weight = "$font.weight.medium",
							color = "$text.primary",
							wrap = true,
						},
						ui.text {
							ui.t("settings.profile.delete.step_up.body"),
							text_size = "$font.size.sm",
							line_height = "$font.line.sm",
							color = "$text.secondary",
							wrap = true,
						},
					}
				),
			}
		end),
	}
end

return M
