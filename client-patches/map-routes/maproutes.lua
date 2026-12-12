-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Project NP: routes on the world map and the minimap (the map routes client mod).
-- Module at a NEW path, lyshineui/projectnp/maproutes.luac (the launcher registers it in the
-- optimized asset catalog). It edits no shipped function itself: two shipped functions can
-- have one mod's hook only, and the map markers mod (client-patches/map-markers) already hooks
-- the ones a route needs. Its module hands them on to this one when it is in the bundle:
--   MagicMap:SetIsVisible(isVisible)  -> Routes.SetVisible(map, isVisible)
--   MagicMap:MapRightClick()          -> Routes.RightClick(map), before its own menu; true
--                                        means the click was ours
--   CompassScreen:CacheAnimations()   -> Routes.CompassReady(compass)
-- and the minimap mod (client-patches/minimap) draws Routes.MinimapLines() and
-- Routes.MinimapIcons() in its rotor.
--
-- A route is a name, one of 8 colours, whether its last waypoint joins its first, whether it
-- is drawn, and up to MAX_POINTS waypoints in order (whole metres on the map).
--
-- On the map:
--   * A Routes tab in the map's side bar (between Wars and Filters) slides out the routes
--     panel where the game's panels slide out: New Route, then a route a row (Show/Hide, Edit, Share, Delete; Delete asks again), routes shared with the player
--     first (Accept, Decline), ROWS rows a page.
--   * Edit mode (New Route or Edit): a bar at the top with the name, the colours, Loop, Undo,
--     Save and Cancel. A right-click on the map adds a waypoint at the end (or after the one
--     picked with Insert After); a right-click on a waypoint opens a menu: Move (the next
--     right-click puts it there), Insert After, Use Picked Icon, Remove. A row of icons in the
--     bar picks the icon new waypoints get (a plain dot or a map marker icon). Nothing reaches
--     the sim before Save; Cancel or closing the map drops the changes.
--   * Share: the group's members as buttons, or a typed name. The other player is told, and
--     finds the route at the top of the panel.
--   * Each shown route is drawn as lines through its waypoints, with a dot (or its icon) on
--     each.
-- The module talks to the sim through the shared hidden channel (client-patches/shared/
-- hidden-channel.lua): it sends "!route ..." and reads the "[Route] " answers
-- (bins/sim/src/world/map_routes.rs has the lines).
--
-- Two copies: the map's script and the compass's each load the module in their own Lua
-- environment (see the map markers module). Both load the routes and read every answer, so
-- each has them: the map's to draw on the map and edit, the compass's for the minimap (which
-- runs in the compass's canvas and so gets that copy from RequireScript). Only the copy that
-- asked says an answer's text; the compass's says that a route was shared with the player.
local Routes = {}

local Channel = RequireScript("LyShineUI.ProjectNP.Shared.HiddenChannel")
local ANSWER_PREFIX = "[Route]"
local CHAT_CANVAS = "LyShineUI/HUD/Chat/Chat.uicanvas"
local POPUP_CANVAS = "LyShineUI/Popup/Popup.uicanvas"
local NAME_MAX = 24                 -- as the sim (map_markers::marker_name)
local MAX_ROUTES = 20               -- as the sim (map_routes.rs)
local MAX_POINTS = 100
local POINTS_PER_LINE = 12          -- waypoints a "pts" line: a chat line has 256 characters
local MAP_EXTENT = 100000
local SEND_GAP = 0.9                -- seconds between lines: the client throttles rapid sends ("Sending
                                    -- too many messages"), counting the map markers' lines too
local WAIT_SECONDS = 8              -- no answer to a part of a save in this long: it is sent again
local PART_TRIES = 3                -- sends of one part before the save gives up
local LIST_RETRY = 8                -- seconds without an answer before the list is asked again
local LIST_TRIES = 6
local COMPASS_START_DELAY = 6       -- seconds after the compass starts before the list is asked
local MAP_START_DELAY = 2.5         -- seconds after the map first opens: the map markers ask first
local GET_RETRY = 8                 -- seconds without an answer before waypoints are asked again
local GET_TRIES = 3
local CHECK_DELAY = 1.5             -- seconds after a route changed before its waypoints are checked
local POLL = 0.15                   -- seconds between zoom checks while the map is open
local CLICK_RADIUS = 22             -- viewport pixels: a right-click this near a waypoint picks it
local CONFIRM_SECONDS = 4
local ROWS = 7                      -- panel rows a page
local LINE_PX = 4                   -- UI pixels (of a 1080-high screen), whatever the zoom
local UI_HEIGHT = 1080
local DOT_PX = 9
local START_DOT_PX = 13
local EDIT_DOT_PX = 16
local ICON_PX = 24                  -- a waypoint's icon
local EDIT_ICON_PX = 30
local LINE_ALPHA = 0.9
local CIRCLE_SPRITE = "lyshineui/images/common/circle_64x64.dds"
-- Buttons of the map's own canvas to copy (a copy of a button of another canvas does not
-- press): the first one found.
local BUTTON_SOURCES = { "RedeemTokensButton", "CenterPlayer", "MapButton" }

-- Indexes 0.. as the sim stores them; the map markers' colours.
local COLORS = {
  { name = "White", r = 1.00, g = 1.00, b = 1.00 },
  { name = "Red", r = 0.93, g = 0.27, b = 0.27 },
  { name = "Orange", r = 1.00, g = 0.60, b = 0.20 },
  { name = "Yellow", r = 1.00, g = 0.88, b = 0.30 },
  { name = "Green", r = 0.40, g = 0.85, b = 0.40 },
  { name = "Cyan", r = 0.35, g = 0.85, b = 0.95 },
  { name = "Blue", r = 0.35, g = 0.55, b = 1.00 },
  { name = "Purple", r = 0.75, g = 0.45, b = 1.00 },
}

-- A waypoint's icon: 0 a plain dot, 1.. these (the map markers' icons, as the sim stores them).
local ICONS = {
  { name = "Pin", path = "lyshineui/images/map/icon/icon_pin.dds" },
  { name = "Chest", path = "lyshineui/images/map/icon/gatherables/chestall.dds" },
  { name = "Fight", path = "lyshineui/images/map/icon/icon_crossedswords_white.dds" },
  { name = "House", path = "lyshineui/images/map/icon/icon_map_house.dds" },
  { name = "Ore", path = "lyshineui/images/map/icon/gatherables/iron_compass.dds" },
  { name = "Herb", path = "lyshineui/images/map/icon/gatherables/herb_compass.dds" },
  { name = "Wood", path = "lyshineui/images/map/icon/gatherables/ironwood_compass.dds" },
  { name = "Hunt", path = "lyshineui/images/map/icon/npcs/wolf_compass.dds" },
  { name = "Inn", path = "lyshineui/images/map/icon/icon_inn.dds" },
  { name = "Storage", path = "lyshineui/images/map/icon/icon_storage.dds" },
}

local function iconPath(icon)
  local entry = ICONS[icon or 0]
  return entry and entry.path or nil
end

-- The edit bar, the waypoint menu and the popup (the panel's sizes are with its code).
local BAR_W = 1240
local BAR_H = 250
local SWATCH = 40
local SWATCH_GAP = 10
local MENU_W = 280
local MENU_ROW = 54
local MENU_H = 12 + 4 * MENU_ROW + 6
local POPUP_W = 760
local POPUP_H = 470

---------------------------------------------------------------------------------------------
-- State (each copy has its own).

local routes = {}            -- id -> { id, name, color, looped, shown, count, points = { {x, y} } }
local offers = {}            -- id -> { id, color, count, from, name }
local loaded = false         -- the whole list arrived
local listing = nil          -- the list page asked for, while the list loads
local incoming = nil         -- the routes of the list pages so far
local listToken = 0
local asking = {}            -- route id -> the first index of the waypoints this copy asked for
local checkTokens = {}       -- route id -> the newest waypoint check
local asked = {}             -- answer kind -> how many this copy asked for and waits on
local lastSerial = nil
local observed = setmetatable({}, { __mode = "k" })
local version = 0            -- grows with every change, for the minimap
local isCompass = false      -- this is the compass's copy
local compass = nil

-- The map's copy only.
local map = nil
local root = nil
local buttonSource = nil
local built = false
local broken = false
local visible = false
local ui = nil               -- { button, panel, bar, menu, popup, draw }
local page = 1
local confirmDelete = nil    -- the route id whose Delete was pressed once
local draft = nil            -- the route being edited (see startEdit)
local menuIndex = nil        -- the waypoint the open waypoint menu is for
local popupMode = nil        -- { kind = "rename" | "share", route }
local saving = nil           -- { id, lines, ends, at, tries, restarted, name, token }: a save under way
local pendingNew = nil       -- { points, name }: a new route waiting for its id
local pendingAccept = {}     -- offer ids this copy accepted

local CENTER = nil
local STRETCH = nil

local later = Channel.Later
local notify = Channel.Notify

local function split(text, separator)
  local parts = {}
  local from = 1
  while true do
    local at = string.find(text, separator, from, true)
    if at == nil then
      table.insert(parts, string.sub(text, from))
      return parts
    end
    table.insert(parts, string.sub(text, from, at - 1))
    from = at + 1
  end
end

local function enable(id, on)
  if id ~= nil then pcall(function() UiElementBus.Event.SetIsEnabled(id, on) end) end
end

local function place(id, anchors, left, top, right, bottom)
  UiTransform2dBus.Event.SetAnchors(id, anchors, false, false)
  UiTransform2dBus.Event.SetOffsets(id, UiOffsets(left, top, right, bottom))
end

local function colorOf(index, alpha)
  local c = COLORS[(index or 0) + 1] or COLORS[1]
  return Color(c.r, c.g, c.b, alpha or 1)
end

local function routeCount()
  local n = 0
  for _ in pairs(routes) do n = n + 1 end
  return n
end

-- The values of `t` by id.
local function sorted(t)
  local list = {}
  for _, value in pairs(t) do table.insert(list, value) end
  table.sort(list, function(a, b) return a.id < b.id end)
  return list
end

local function copyPoints(points)
  local list = {}
  for i, p in ipairs(points) do list[i] = { x = p.x, y = p.y, icon = p.icon or 0 } end
  return list
end

local function tidyName(name)
  name = string.gsub(string.gsub(name or "", "^%s+", ""), "%s+$", "")
  return (string.gsub(name, "%s+", " "))
end

-- Why the sim would refuse route name `name`, or nil when it takes it.
local function nameProblem(name)
  name = tidyName(name)
  local length = string.len(name)
  if length == 0 then return "Give the route a name." end
  if length > NAME_MAX then return "A name has at most " .. NAME_MAX .. " characters." end
  if string.find(name, "^[%w '%.!_%-%?#&%(%)%+:]+$") == nil then
    return "Use letters, digits, spaces and - _ ' . ! ? # & ( ) + : only."
  end
  return nil
end

-- "<id>,<color>,<loop>,<shown>,<count>,<name>"
local function readRoute(field)
  local id, color, looped, shown, count, name =
    string.match(field or "", "^(%d+),(%d+),([01]),([01]),(%d+),(.*)$")
  if id == nil then return nil end
  return { id = tonumber(id), color = tonumber(color), looped = looped == "1",
    shown = shown == "1", count = tonumber(count), name = name, points = {} }
end

-- "<offer>,<color>,<count>,<from>,<name>"
local function readOffer(field)
  local id, color, count, from, name = string.match(field or "", "^(%d+),(%d+),(%d+),([^,]*),(.*)$")
  if id == nil then return nil end
  return { id = tonumber(id), color = tonumber(color), count = tonumber(count), from = from, name = name }
end

---------------------------------------------------------------------------------------------
-- Talking to the sim: one line every SEND_GAP seconds, in order.

local queue = {}
local pumping = false
local sendOwner = {}

local function pump()
  local line = table.remove(queue, 1)
  if line == nil then
    pumping = false
    return
  end
  Channel.Send(line)
  later(sendOwner, SEND_GAP, pump)
end

local function enqueue(line)
  table.insert(queue, line)
  if not pumping then
    pumping = true
    pump()
  end
end

-- A line whose answer (of `kind`) this copy says.
local function ask(kind, line)
  asked[kind] = (asked[kind] or 0) + 1
  enqueue(line)
end

local function takeAsked(kind)
  if (asked[kind] or 0) > 0 then
    asked[kind] = asked[kind] - 1
    return true
  end
  return false
end

local function askList(listPage, tries)
  listToken = listToken + 1
  local token = listToken
  listing = listPage
  enqueue("!route list " .. listPage)
  later({}, LIST_RETRY, function()
    if listToken ~= token or listing ~= listPage then return end
    if (tries or 0) < LIST_TRIES then askList(listPage, (tries or 0) + 1) end
  end)
end

-- A throttled line is lost, so waypoints not answered in GET_RETRY seconds are asked again.
local function askPoints(id, from, tries)
  if asking[id] == from and tries == nil then return end
  asking[id] = from
  enqueue("!route get " .. id .. " " .. from)
  -- The lines ahead of it in the queue go first.
  later({}, GET_RETRY + #queue * SEND_GAP, function()
    if asking[id] ~= from then return end
    if (tries or 0) < GET_TRIES then askPoints(id, from, (tries or 0) + 1) else asking[id] = nil end
  end)
end

local redraw = nil           -- the map's copy: draws the routes and the panel again

local function changed()
  version = version + 1
  if redraw ~= nil then pcall(redraw) end
end

-- A moment after route `id` changed, its waypoints are asked for again when this copy's do not
-- match the sim's (another copy saved them, or a route was accepted).
local function checkPoints(id)
  checkTokens[id] = (checkTokens[id] or 0) + 1
  local token = checkTokens[id]
  later({}, CHECK_DELAY, function()
    if checkTokens[id] ~= token then return end
    local route = routes[id]
    if route == nil or (saving ~= nil and saving.id == id) then return end
    if route.stale or #route.points ~= route.count then
      asking[id] = nil
      askPoints(id, 0)
    end
  end)
end

---------------------------------------------------------------------------------------------
-- Saving (the map's copy).

local function finishSave(ok)
  if saving == nil then return end
  local done = saving
  saving = nil
  if ok then
    notify("Saved the route " .. done.name .. ".")
  else
    notify("Could not save the route " .. done.name .. ". Edit it and save again.")
  end
  local route = routes[done.id]
  if route ~= nil and not ok then
    route.stale = true
    checkPoints(done.id)
  end
end

-- Sends part `saving.at` of the save. A part has no answer when its line or the answer was
-- lost (the client drops lines sent too fast): it is sent again, at most PART_TRIES times.
-- Sending the same part twice is harmless: the sim cuts the route back to the part's start.
local function sendPart()
  local s = saving
  if s == nil then return end
  local at, tries = s.at, s.tries + 1
  s.tries = tries
  ask("pts", s.lines[at])
  later({}, WAIT_SECONDS + #queue * SEND_GAP, function()
    if saving ~= s or s.at ~= at or s.tries ~= tries then return end
    if tries < PART_TRIES then sendPart() else finishSave(false) end
  end)
end

-- Answer to a part of the save: the route now has `count` waypoints.
local function partSaved(count)
  local s = saving
  if count ~= s.ends[s.at] then return end -- a late answer to a part sent twice
  s.at = s.at + 1
  s.tries = 0
  if s.at > #s.lines then finishSave(true) else sendPart() end
end

-- A part refused: the sim did not have the parts before it (a line lost on the way). The save
-- starts over once.
local function partRefused()
  local s = saving
  if s.restarted then
    finishSave(false)
    return
  end
  s.restarted = true
  s.at, s.tries = 1, 0
  sendPart()
end

-- Sends `points` of route `id` one part after the other; this copy keeps them as the route's.
local function sendPoints(id, points, name)
  local lines, ends = {}, {}
  if #points == 0 then
    table.insert(lines, "!route pts " .. id .. " 0")
    table.insert(ends, 0)
  end
  for start = 0, #points - 1, POINTS_PER_LINE do
    local words = {}
    local last = math.min(#points, start + POINTS_PER_LINE)
    for i = start + 1, last do
      local p = points[i]
      local word = p.x .. "," .. p.y
      if (p.icon or 0) > 0 then word = word .. "," .. p.icon end
      table.insert(words, word)
    end
    table.insert(lines, "!route pts " .. id .. " " .. start .. " " .. table.concat(words, " "))
    table.insert(ends, last)
  end
  saving = { id = id, lines = lines, ends = ends, at = 1, tries = 0, name = name }
  local route = routes[id]
  if route ~= nil then
    route.points = copyPoints(points)
    route.stale = false
  end
  sendPart()
  changed()
end

---------------------------------------------------------------------------------------------
-- Answers.

-- The route of answer `field` in this copy's list, keeping the waypoints it has.
local function upsert(field)
  local header = readRoute(field)
  if header == nil then return nil end
  local route = routes[header.id]
  if route == nil then
    routes[header.id] = header
    route = header
  else
    route.name, route.color, route.looped = header.name, header.color, header.looped
    route.shown, route.count = header.shown, header.count
  end
  return route
end

local function onList(listPage, pages, fields)
  if listing ~= listPage then return end
  if listPage == 1 then incoming = {} end
  if incoming == nil then return end
  for at = 1, #fields - 1 do
    local header = readRoute(fields[at])
    if header ~= nil then
      local old = routes[header.id]
      if old ~= nil and not old.stale and #old.points == header.count then header.points = old.points end
      incoming[header.id] = header
    end
  end
  if listPage < pages then
    askList(listPage + 1)
    return
  end
  listToken = listToken + 1
  listing = nil
  routes = incoming
  incoming = nil
  loaded = true
  for id, route in pairs(routes) do
    if #route.points ~= route.count then askPoints(id, 0) end
  end
  changed()
end

local function onGet(id, from, fields)
  local route = routes[id]
  if route == nil then return end
  if from == 0 then route.points = {} end
  local at = from
  for word in string.gmatch(fields[1] or "", "%S+") do
    local x, y, icon = string.match(word, "^(%-?%d+),(%-?%d+),?(%d*)$")
    if x ~= nil then
      at = at + 1
      route.points[at] = { x = tonumber(x), y = tonumber(y), icon = tonumber(icon) or 0 }
    end
  end
  while #route.points > route.count do table.remove(route.points) end
  if asking[id] == from then
    asking[id] = nil
    if at < route.count and at > from then
      askPoints(id, at)
    else
      route.stale = false
    end
  end
  changed()
end

-- "[Route] <serial> <kind> <ok> <a> <b>|<field>|...|<text>"
local function onAnswer(text)
  local kind, ok, a, b, rest = string.match(text, "^%[Route%] %d+ (%a+) (%d) (%d+) (%d+)|(.*)$")
  if kind == nil then return end
  local fields = split(rest, "|")
  local said = fields[#fields] or ""
  a, b = tonumber(a), tonumber(b)
  if kind == "list" then
    onList(a, b, fields)
  elseif kind == "get" then
    if ok == "1" then onGet(a, b, fields) end
  elseif kind == "offers" then
    offers = {}
    for at = 1, #fields - 1 do
      local offer = readOffer(fields[at])
      if offer ~= nil then offers[offer.id] = offer end
    end
    changed()
  elseif kind == "offer" then
    local offer = readOffer(fields[1])
    if offer ~= nil then
      offers[offer.id] = offer
      if isCompass then
        notify(offer.from .. " shared the route " .. offer.name .. " with you. Open the map's Routes to take it.")
      end
    end
    changed()
  elseif kind == "share" then
    if takeAsked(kind) then notify(said) end
  elseif kind == "decline" then
    local mine = takeAsked(kind)
    if ok == "1" then offers[a] = nil end
    if mine and ok ~= "1" then notify(said) end
    changed()
  else
    -- new, set, show, pts, del, accept: the route changed (or the change was refused).
    local mine = takeAsked(kind)
    if ok == "1" then
      if kind == "del" then
        routes[a] = nil
      else
        local route = upsert(fields[1])
        if route ~= nil then
          if kind == "pts" then
            if mine and saving ~= nil and saving.id == route.id then
              partSaved(b)
            else
              -- Another copy saved it: this copy's waypoints are old.
              route.stale = true
            end
          end
          if kind == "accept" and mine then
            local first = table.remove(pendingAccept, 1)
            if first ~= nil then offers[first] = nil end
            notify("Added the route " .. route.name .. ".")
          end
          if kind == "new" and mine and pendingNew ~= nil then
            local pending = pendingNew
            pendingNew = nil
            sendPoints(route.id, pending.points, route.name)
          end
          checkPoints(route.id)
        end
      end
    elseif mine and kind == "pts" and saving ~= nil then
      partRefused()
    else
      if mine then notify(said) end
      if mine and kind == "new" then pendingNew = nil end
      if mine and kind == "accept" then table.remove(pendingAccept, 1) end
      if mine and kind == "set" and saving ~= nil then finishSave(false) end
      if mine and kind == "show" then
        -- The optimistic show/hide is wrong: ask the list again.
        askList(1)
      end
    end
    changed()
  end
end

-- Watches the answers through `element`'s data layer. Two watchers of this copy may see one
-- answer: its serial lets it count once. `atOnce`: put the group alert back at once (the
-- map's); else a moment later, so the map's copy, which watches later, still sees it.
local RESTORE_DELAY = 0.1
local function observeAnswers(element, atOnce)
  if element == nil or observed[element] then return end
  observed[element] = true
  Channel.Watch(element, Routes, ANSWER_PREFIX .. " ", function(value)
    local serial = string.match(value, "^%[Route%] (%d+) ")
    if serial == nil or serial ~= lastSerial then
      lastSerial = serial
      onAnswer(value)
    end
  end, function()
    if atOnce then return nil end
    return RESTORE_DELAY
  end)
end

---------------------------------------------------------------------------------------------
-- The minimap (the compass's copy; client-patches/minimap draws them).

local minimapVersion = -1
local minimapLines = {}

-- A number that changes whenever the shown routes do.
function Routes.MinimapVersion()
  return version
end

-- The shown routes' lines, each { x1, y1, x2, y2, color (Color) }, in metres on the map.
function Routes.MinimapLines()
  if minimapVersion == version then return minimapLines end
  local list = {}
  for _, route in pairs(routes) do
    local points = route.points
    if route.shown and #points >= 2 then
      local color = colorOf(route.color, LINE_ALPHA)
      for i = 1, #points - 1 do
        table.insert(list, { x1 = points[i].x, y1 = points[i].y, x2 = points[i + 1].x, y2 = points[i + 1].y, color = color })
      end
      if route.looped and #points >= 3 then
        local last = points[#points]
        table.insert(list, { x1 = last.x, y1 = last.y, x2 = points[1].x, y2 = points[1].y, color = color })
      end
    end
  end
  minimapLines = list
  minimapVersion = version
  return list
end

local MINIMAP_ICON_PX = 20
local minimapIconsVersion = -1
local minimapIcons = {}

-- The shown routes' waypoint icons for the minimap: { x, y, icon (sprite path), size }.
function Routes.MinimapIcons()
  if minimapIconsVersion == version then return minimapIcons end
  local list = {}
  for _, route in pairs(routes) do
    if route.shown then
      for _, p in ipairs(route.points) do
        local path = iconPath(p.icon)
        if path ~= nil then
          table.insert(list, { x = p.x, y = p.y, icon = path, size = MINIMAP_ICON_PX })
        end
      end
    end
  end
  minimapIcons = list
  minimapIconsVersion = version
  return list
end

-- CompassScreen:CacheAnimations(), through the map markers module: the compass started (also
-- after the HUD loads again). The list is asked for a moment later if no copy asked yet.
local function compassReady(c)
  compass = c
  isCompass = true
  lastSerial = nil
  observeAnswers(c, false)
  if not loaded and listing == nil then
    listing = 0
    later({}, COMPASS_START_DELAY, function()
      if not loaded then askList(1) end
    end)
  end
end

function Routes.CompassReady(c)
  pcall(compassReady, c)
end

---------------------------------------------------------------------------------------------
-- The lines on the world map (the map's copy). They live in a container that is the markers
-- layer's first child, so the layer's icons show over them. Each is placed by anchors (the
-- layer's WorldPositionToAnchors) and by pixel offsets, which change with the zoom: they are
-- placed again whenever the layer's size or scale changes.

local draw = nil             -- { container, probeA, probeB, lines, dots, placed, w, h, scale }

local function layer()
  return map and map.MarkersLayer
end

local function exists(id)
  if id == nil then return false end
  local ok, parent = pcall(function() return UiElementBus.Event.GetParent(id) end)
  return ok and parent ~= nil and parent:IsValid()
end

-- A copy of element `name` of loaded canvas `path` (or of the map canvas when nil).
local function cloneFrom(path, name, parent)
  local canvas = map.canvasId
  if path ~= nil then canvas = UiCanvasManagerBus.Broadcast.FindLoadedCanvasByPathName(path) end
  if canvas == nil or not canvas:IsValid() then return nil end
  local source = UiCanvasBus.Event.FindElementByName(canvas, name)
  if source == nil or not source:IsValid() then return nil end
  local id = UiCanvasBus.Event.CloneElement(map.canvasId, source, parent, EntityId())
  if id == nil or not id:IsValid() then return nil end
  UiElementBus.Event.SetIsEnabled(id, true)
  return id
end

-- A plain image under `parent`: a copy of the popup's close icon, given `path` ("" is a plain
-- rectangle), turning about its centre.
local function image(parent, path)
  local id = cloneFrom(POPUP_CANVAS, "CloseButtonIcon", parent)
  if id == nil then return nil end
  pcall(function() UiImageBus.Event.SetImageType(id, eUiImageType_Stretched) end)
  pcall(function() UiImageBus.Event.SetSpritePathname(id, path or "") end)
  pcall(function() UiTransformBus.Event.SetPivot(id, Vector2(0.5, 0.5)) end)
  pcall(function() UiTransformBus.Event.SetZRotation(id, 0) end)
  return id
end

local function makeContainer()
  local l = layer()
  if l == nil then return nil end
  local made = { lines = {}, dots = {}, icons = {}, placed = {}, w = 0, h = 0, scale = 0 }
  made.container = image(l.entityId, "")
  if made.container == nil then return nil end
  place(made.container, STRETCH, 0, 0, 0, 0)
  pcall(function() UiImageBus.Event.SetAlpha(made.container, 0) end)
  pcall(function() UiTransformBus.Event.SetZRotation(made.container, 0) end)
  -- First under the layer, so the layer's icons show over the lines.
  pcall(function()
    local first = UiElementBus.Event.GetChild(l.entityId, 0)
    if first ~= nil and first:IsValid() and first ~= made.container then
      UiElementBus.Event.Reparent(made.container, l.entityId, first)
    end
  end)
  -- Lines and dots in one layer, the waypoints' icons in one over it.
  local function sublayer()
    local id = image(made.container, "")
    if id == nil then return nil end
    place(id, STRETCH, 0, 0, 0, 0)
    pcall(function() UiImageBus.Event.SetAlpha(id, 0) end)
    return id
  end
  made.lineLayer = sublayer() or made.container
  made.iconLayer = sublayer() or made.container
  -- Two invisible points at the container's top corners: their viewport distance over its
  -- width is the zoom.
  -- Two on the canvas's top element, at its top and bottom: the screen's height in viewport
  -- pixels. (That element is 100 units wide in game, whatever the screen, so its own size says
  -- nothing.)
  local function probe(parent, x, y)
    local id = image(parent, "")
    if id == nil then return nil end
    y = y or 0
    place(id, UiAnchors(x, y, x, y), 0, 0, 0, 0)
    pcall(function() UiImageBus.Event.SetAlpha(id, 0) end)
    return id
  end
  made.probeA = probe(made.container, 0)
  made.probeB = probe(made.container, 1)
  made.rootA = probe(root, 0, 0)
  made.rootB = probe(root, 0, 1)
  if made.probeA == nil or made.probeB == nil then return nil end
  return made
end

-- Canvas pixels a pixel of the container is now (the zoom), and the container's size.
local function measure()
  local w, h, scale = 0, 0, 0
  pcall(function()
    w = UiTransform2dBus.Event.GetLocalWidth(draw.container)
    h = UiTransform2dBus.Event.GetLocalHeight(draw.container)
    local a = UiTransformBus.Event.GetViewportPosition(draw.probeA)
    local b = UiTransformBus.Event.GetViewportPosition(draw.probeB)
    -- Viewport pixels a UI pixel: the game's UI is laid out 1080 high, whatever the screen.
    local viewportPerCanvas = 1
    pcall(function()
      local ra = UiTransformBus.Event.GetViewportPosition(draw.rootA)
      local rb = UiTransformBus.Event.GetViewportPosition(draw.rootB)
      if rb.y - ra.y > 0 then viewportPerCanvas = (rb.y - ra.y) / UI_HEIGHT end
    end)
    if w > 0 then scale = (b.x - a.x) / w / viewportPerCanvas end
  end)
  if scale <= 0 then scale = 1 end
  return w, h, scale
end

local function layoutOne(item)
  local w, h, scale = draw.w, draw.h, draw.scale
  if item.kind == "line" then
    local x1, y1 = item.a1x * w, item.a1y * h
    local x2, y2 = item.a2x * w, item.a2y * h
    local dx, dy = x2 - x1, y2 - y1
    local length = math.sqrt(dx * dx + dy * dy)
    local thick = LINE_PX / scale
    local mx, my = (item.a1x + item.a2x) / 2, (item.a1y + item.a2y) / 2
    place(item.id, UiAnchors(mx, my, mx, my), -length / 2, -thick / 2, length / 2, thick / 2)
    UiTransformBus.Event.SetZRotation(item.id, math.deg(math.atan2(dy, dx)))
  else
    local half = item.px / scale / 2
    place(item.id, UiAnchors(item.ax, item.ay, item.ax, item.ay), -half, -half, half, half)
  end
end

local function layoutAll()
  for _, item in ipairs(draw.placed) do pcall(layoutOne, item) end
end

local function anchorsAt(p)
  local a = layer():WorldPositionToAnchors(Vector3(p.x, p.y, 0))
  return a.left, a.top
end

local function inBounds(p)
  local yes = true
  pcall(function() yes = map:IsWorldPositionInBounds(Vector3(p.x, p.y, 0)) end)
  return yes ~= false
end

-- The pooled element `n` of `pool` (made when missing).
local function pooled(pool, n, path, parent)
  local id = pool[n]
  if id == nil then
    id = image(parent or draw.lineLayer or draw.container, path)
    if id == nil then return nil end
    pool[n] = id
  end
  enable(id, true)
  return id
end

-- What the map shows: every shown route but the one edited, and the draft. Each entry is
-- { points, color, looped, edit }.
local function drawnRoutes()
  local list = {}
  for _, route in ipairs(sorted(routes)) do
    if route.shown and not (draft ~= nil and draft.id == route.id) then
      table.insert(list, { points = route.points, color = route.color, looped = route.looped })
    end
  end
  if draft ~= nil then
    table.insert(list, { points = draft.points, color = draft.color, looped = draft.looped, edit = true })
  end
  return list
end

local function drawMap()
  if map == nil or not visible then return end
  local l = layer()
  if l == nil then return end
  if draw == nil or not exists(draw.container) then
    draw = makeContainer()
    if draw == nil then return end
  end
  draw.w, draw.h, draw.scale = measure()
  draw.placed = {}
  draw.editDots = {}
  local lines, dots, icons = 0, 0, 0
  for _, route in ipairs(drawnRoutes()) do
    local points = route.points
    local anchors = {}
    for i, p in ipairs(points) do
      if inBounds(p) then
        local ax, ay = anchorsAt(p)
        anchors[i] = { x = ax, y = ay }
      end
    end
    local function segment(i, j)
      local a1, a2 = anchors[i], anchors[j]
      if a1 == nil or a2 == nil then return end
      lines = lines + 1
      local id = pooled(draw.lines, lines, "")
      if id == nil then return end
      pcall(function() UiImageBus.Event.SetColor(id, colorOf(route.color, LINE_ALPHA)) end)
      table.insert(draw.placed, { kind = "line", id = id, a1x = a1.x, a1y = a1.y, a2x = a2.x, a2y = a2.y })
    end
    for i = 1, #points - 1 do segment(i, i + 1) end
    if route.looped and #points >= 3 then segment(#points, 1) end
    for i = 1, #points do
      local at = anchors[i]
      if at ~= nil then
        dots = dots + 1
        local id = pooled(draw.dots, dots, CIRCLE_SPRITE)
        if id ~= nil then
          local px = DOT_PX
          local color = colorOf(route.color)
          if route.edit then
            px = EDIT_DOT_PX
            if i == menuIndex or (draft.moving ~= nil and i == draft.moving) or (draft.insertAt ~= nil and i == draft.insertAt) then
              color = Color(1, 1, 1, 1)
            end
            draw.editDots[i] = id
          end
          if i == 1 then px = px + (START_DOT_PX - DOT_PX) end
          pcall(function() UiImageBus.Event.SetColor(id, color) end)
          table.insert(draw.placed, { kind = "dot", id = id, ax = at.x, ay = at.y, px = px })
        end
        local path = iconPath(points[i].icon)
        if path ~= nil then
          icons = icons + 1
          local iconId = pooled(draw.icons, icons, path, draw.iconLayer)
          if iconId ~= nil then
            pcall(function() UiImageBus.Event.SetSpritePathname(iconId, path) end)
            pcall(function() UiImageBus.Event.SetColor(iconId, Color(1, 1, 1, 1)) end)
            local size = route.edit and EDIT_ICON_PX or ICON_PX
            table.insert(draw.placed, { kind = "icon", id = iconId, ax = at.x, ay = at.y, px = size })
          end
        end
      end
    end
  end
  for n = lines + 1, #draw.lines do enable(draw.lines[n], false) end
  for n = dots + 1, #draw.dots do enable(draw.dots[n], false) end
  for n = icons + 1, #draw.icons do enable(draw.icons[n], false) end
  layoutAll()
end

local function hideMap()
  if draw == nil then return end
  for _, id in ipairs(draw.lines) do enable(id, false) end
  for _, id in ipairs(draw.dots) do enable(id, false) end
  for _, id in ipairs(draw.icons) do enable(id, false) end
end

-- While the map is open: placed again when the zoom changed.
local pollToken = 0
local pollOwner = {}
local onPoll = nil           -- set below: keeps our side bar tab in place
local function poll(token)
  if token ~= pollToken or not visible then return end
  if onPoll ~= nil then pcall(onPoll) end
  if draw == nil then
    later(pollOwner, POLL, function() poll(token) end)
    return
  end
  local w, h, scale = measure()
  local function moved(x, y) return math.abs(x - y) > math.max(0.005 * math.abs(y), 0.001) end
  if moved(w, draw.w) or moved(h, draw.h) or moved(scale, draw.scale) then
    draw.w, draw.h, draw.scale = w, h, scale
    layoutAll()
  end
  later(pollOwner, POLL, function() poll(token) end)
end

local function startPoll()
  pollToken = pollToken + 1
  local token = pollToken
  later(pollOwner, POLL, function() poll(token) end)
end

---------------------------------------------------------------------------------------------
-- Buttons and popups (the map's copy).

local function findButtonSource()
  for _, name in ipairs(BUTTON_SOURCES) do
    local id = UiCanvasBus.Event.FindElementByName(map.canvasId, name)
    if id ~= nil and id:IsValid() then return id end
  end
  return nil
end

local function cloneButton(parent, anchors, left, top, width, height, text, callback)
  if buttonSource == nil then return nil end
  local id = UiCanvasBus.Event.CloneElement(map.canvasId, buttonSource, parent, EntityId())
  if id == nil or not id:IsValid() then return nil end
  UiElementBus.Event.SetIsEnabled(id, true)
  place(id, anchors, left, top, left + width, top + height)
  local button = map.registrar:GetEntityTable(id)
  if button == nil then return nil end
  pcall(function() button:SetAnimPositionDuration(0) end)
  pcall(function() button:SetSize(width, height) end)
  pcall(function() button:SetButtonStyle(button.BUTTON_STYLE_DEFAULT) end)
  pcall(function() button:SetTextAlignment(button.TEXT_ALIGN_CENTER) end)
  pcall(function() button:SetText(text or "") end)
  pcall(function() button:SetCallback(function() pcall(callback) end, Routes) end)
  return button
end

local function setText(button, text)
  if button ~= nil then pcall(function() button:SetText(text) end) end
end

-- An invisible button: takes the click for an image that does not press.
local function overlay(parent, anchors, left, top, width, height, tooltip, callback)
  local over = cloneButton(parent, anchors, left, top, width, height, "", callback)
  if over == nil then return nil end
  pcall(function() UiFaderBus.Event.SetFadeValue(over.entityId, 0) end)
  if tooltip ~= nil then pcall(function() over:SetTooltip(tooltip) end) end
  return over
end

-- A copy of the popup's text `name` ("Title" or "Description") under `parent`.
local function text(parent, name, anchors, left, top, right, bottom, size, align)
  local id = cloneFrom(POPUP_CANVAS, name, parent)
  if id == nil then return nil end
  place(id, anchors, left, top, right, bottom)
  if size ~= nil then pcall(function() UiTextBus.Event.SetFontSize(id, size) end) end
  pcall(function() UiTextBus.Event.SetHorizontalTextAlignment(id, align or eUiHAlign_Center) end)
  pcall(function() UiTextBus.Event.SetText(id, "") end)
  return id
end

local function setLabel(id, value, color)
  if id == nil then return end
  pcall(function() UiTextBus.Event.SetText(id, value) end)
  if color ~= nil then pcall(function() UiTextBus.Event.SetColor(id, color) end) end
end

local function frame(parent, anchors, left, top, right, bottom)
  local id = cloneFrom(POPUP_CANVAS, "FrameMultiBg", parent)
  if id == nil then return nil end
  place(id, anchors, left, top, right, bottom)
  return id
end

local function showParts(parts, on)
  for _, id in ipairs(parts) do enable(id, on) end
end

-- The top element of the map canvas.
local function topOf(id)
  local top = id
  for _ = 1, 64 do
    local parent = nil
    pcall(function() parent = UiElementBus.Event.GetParent(top) end)
    if parent == nil or not parent:IsValid() then return top end
    top = parent
  end
  return top
end

---------------------------------------------------------------------------------------------
-- The text popup: the route's name, or who to share it with.

local refreshPanel = nil
local refreshBar = nil

local function fieldText()
  local value = ""
  pcall(function() value = UiTextInputBus.Event.GetText(ui.popup.field) or "" end)
  return value
end

local function closePopup()
  if popupMode == nil then return end
  popupMode = nil
  showParts(ui.popup.parts, false)
  pcall(function() SetActionmapsForTextInput(map.canvasId, false) end)
end

-- The group's other members, by name.
local function groupNames()
  local names, seen = {}, {}
  local own = nil
  pcall(function() own = map.dataLayer:GetDataFromNode("Hud.LocalPlayer.PlayerName") end)
  local most = 5
  pcall(function() most = map.dataLayer:GetDataFromNode("Hud.LocalPlayer.Group.MaxMembers") or 5 end)
  for i = 0, most do
    local name = nil
    pcall(function() name = map.dataLayer:GetDataFromNode("Hud.LocalPlayer.Group.Members." .. i .. ".CharacterName") end)
    if type(name) == "string" and name ~= "" and name ~= own and not seen[name] then
      seen[name] = true
      table.insert(names, name)
    end
  end
  return names
end

local function share(route, name)
  name = tidyName(name)
  if name == "" or string.find(name, "|", 1, true) ~= nil then
    notify("Type the name of the player to share with.")
    return
  end
  closePopup()
  ask("share", "!route share " .. route.id .. " " .. name)
end

local function onPopupOk()
  if popupMode == nil then return end
  local value = fieldText()
  if popupMode.kind == "rename" then
    local problem = nameProblem(value)
    if problem ~= nil then
      setLabel(ui.popup.hint, problem)
      notify(problem)
      return
    end
    if draft ~= nil then draft.name = tidyName(value) end
    closePopup()
    if refreshBar ~= nil then refreshBar() end
  else
    share(popupMode.route, value)
  end
end

local function openPopup(mode)
  popupMode = mode
  local p = ui.popup
  showParts(p.parts, true)
  local names = {}
  if mode.kind == "rename" then
    setLabel(p.title, "ROUTE NAME")
    setLabel(p.hint, "1 to " .. NAME_MAX .. " letters, digits, spaces and - _ ' . ! ? # & ( ) + :")
    setText(p.ok, "OK")
  else
    names = groupNames()
    setLabel(p.title, "SHARE " .. string.upper(mode.route.name))
    setLabel(p.hint, #names > 0 and "Pick a group member, or type a player's name." or "Type the name of a player near you.")
    setText(p.ok, "Share")
  end
  for i, button in ipairs(p.members) do
    local name = names[i]
    enable(button.entityId, name ~= nil)
    if name ~= nil then
      setText(button, name)
      pcall(function()
        button:SetCallback(function() share(mode.route, name) end, Routes)
      end)
    end
  end
  pcall(function()
    UiTextInputBus.Event.SetText(p.field, mode.kind == "rename" and (draft and draft.name or "") or "")
    UiCanvasBus.Event.SetActiveInteractable(map.canvasId, p.field, true)
    UiTextInputBus.Event.BeginEdit(p.field)
  end)
  pcall(function() SetActionmapsForTextInput(map.canvasId, true) end)
end

local function buildPopup()
  local made = { parts = {}, members = {} }
  local function keep(id)
    if id ~= nil then table.insert(made.parts, id) end
    return id
  end
  local blocker = overlay(root, STRETCH, 0, 0, 10, 10, nil, function() end)
  if blocker ~= nil then
    place(blocker.entityId, STRETCH, -2000, -2000, 2000, 2000)
    keep(blocker.entityId)
  end
  local scrim = keep(cloneFrom(POPUP_CANVAS, "PopupScrim", root))
  if scrim ~= nil then place(scrim, STRETCH, -2000, -2000, 2000, 2000) end
  local f = keep(frame(root, CENTER, -POPUP_W / 2, -POPUP_H / 2, POPUP_W / 2, POPUP_H / 2))
  if f == nil then return nil end
  local top = -POPUP_H / 2
  made.title = text(f, "Title", CENTER, -POPUP_W / 2 + 40, top + 30, POPUP_W / 2 - 40, top + 80)
  local divider = cloneFrom(POPUP_CANVAS, "Divider", f)
  if divider ~= nil then place(divider, CENTER, -POPUP_W / 2 + 30, top + 92, POPUP_W / 2 - 30, top + 98) end
  -- Group members: up to four buttons in a row.
  for i = 1, 4 do
    local left = -340 + (i - 1) * 172
    local button = cloneButton(f, CENTER, left, top + 120, 164, 46, "", function() end)
    if button ~= nil then
      enable(button.entityId, false)
      table.insert(made.members, button)
    end
  end
  -- The text box: a copy of the chat window's whisper box.
  local field = cloneFrom(CHAT_CANVAS, "WhisperTextField", f)
  if field == nil then return nil end
  place(field, CENTER, -290, top + 190, 290, top + 242)
  for _, name in ipairs({ "AnimationSpinner", "WhisperTextTip", "WhisperPlaceholderText" }) do
    pcall(function()
      local child = UiElementBus.Event.FindChildByName(field, name)
      if child ~= nil and child:IsValid() then UiElementBus.Event.SetIsEnabled(child, false) end
    end)
  end
  pcall(function() UiTextInputBus.Event.SetMaxStringLength(field, 40) end)
  pcall(function()
    made.enter = UiTextInputNotificationBus.Connect({
      OnTextInputEnter = function() pcall(onPopupOk) end,
      OnTextInputChange = function() end,
      OnTextInputEndEdit = function() end,
    }, field)
  end)
  made.field = field
  made.hint = text(f, "Description", CENTER, -320, top + 252, 320, top + 300, 22)
  made.ok = cloneButton(f, CENTER, -200, POPUP_H / 2 - 90, 180, 50, "OK", onPopupOk)
  made.cancel = cloneButton(f, CENTER, 20, POPUP_H / 2 - 90, 180, 50, "Cancel", closePopup)
  if made.ok == nil then return nil end
  pcall(function() made.ok:SetButtonStyle(made.ok.BUTTON_STYLE_CTA) end)
  showParts(made.parts, false)
  return made
end

---------------------------------------------------------------------------------------------
-- Edit mode.

local function closeMenu()
  menuIndex = nil
  if ui ~= nil and ui.menu ~= nil then showParts(ui.menu.parts, false) end
end

local function hint()
  if draft == nil then return "" end
  if draft.moving ~= nil then
    return "Right-click where waypoint " .. draft.moving .. " goes."
  end
  if draft.insertAt ~= nil then
    return "Adding after waypoint " .. draft.insertAt .. ". Right-click the last waypoint and pick Insert After to add at the end again."
  end
  return "Right-click the map to add a waypoint. Right-click a waypoint to move it, add after it, change its icon or remove it."
end

refreshBar = function()
  if ui == nil or ui.bar == nil then return end
  local b = ui.bar
  local on = draft ~= nil
  showParts(b.parts, on)
  if not on then return end
  setLabel(b.title, "EDITING ROUTE: " .. string.upper(draft.name) .. "   (" .. #draft.points .. "/" .. MAX_POINTS .. " waypoints)", colorOf(draft.color))
  setLabel(b.hint, hint())
  for index, swatch in ipairs(b.swatches) do
    pcall(function()
      UiImageBus.Event.SetColor(swatch, colorOf(index - 1))
      UiImageBus.Event.SetAlpha(swatch, (draft.color == index - 1) and 1 or 0.35)
    end)
  end
  setLabel(b.iconLabel, "Icon for new waypoints:")
  for icon, swatch in pairs(b.icons or {}) do
    pcall(function()
      if icon == 0 then UiImageBus.Event.SetColor(swatch, colorOf(draft.color)) end
      UiImageBus.Event.SetAlpha(swatch, (draft.icon == icon) and 1 or 0.35)
    end)
  end
  setText(b.loop, draft.looped and "Loop: On" or "Loop: Off")
  pcall(function() b.undo:SetEnabled(#draft.undo > 0) end)
end

-- Edit mode's helpers; only these five leave the block.
local endEdit, startEdit, buildBar, buildMenu, editRightClick
do
local function pushUndo()
  table.insert(draft.undo, copyPoints(draft.points))
  if #draft.undo > 50 then table.remove(draft.undo, 1) end
end

local function editChanged()
  refreshBar()
  drawMap()
end

function endEdit()
  draft = nil
  closeMenu()
  closePopup()
  if refreshBar ~= nil then refreshBar() end
end

function startEdit(route)
  closeMenu()
  if route == nil then
    if routeCount() >= MAX_ROUTES then
      notify("You can keep at most " .. MAX_ROUTES .. " routes.")
      return
    end
    -- "Route <n>", the lowest n no route has.
    local n, taken = 1, {}
    for _, r in pairs(routes) do taken[r.name] = true end
    while taken["Route " .. n] do n = n + 1 end
    draft = { id = nil, name = "Route " .. n, color = n % #COLORS, looped = false, points = {}, undo = {}, icon = 0 }
  else
    if #route.points ~= route.count then
      notify("That route is still loading.")
      return
    end
    draft = { id = route.id, name = route.name, color = route.color, looped = route.looped, icon = 0,
      shown = route.shown, points = copyPoints(route.points), undo = {} }
  end
  if ui.panel ~= nil then showParts(ui.panel.parts, false) end
  ui.panelOpen = false
  if ui.tab ~= nil then pcall(function() ui.tab:SetUnselected() end) end
  editChanged()
end

local function onSave()
  if draft == nil then return end
  if saving ~= nil or pendingNew ~= nil then
    notify("The last route is still being saved.")
    return
  end
  if #draft.points < 2 then
    notify("A route needs 2 waypoints or more.")
    return
  end
  local d = draft
  endEdit()
  local points = copyPoints(d.points)
  local loop = d.looped and 1 or 0
  if d.id == nil then
    local pending = { points = points, name = d.name }
    pendingNew = pending
    ask("new", "!route new " .. d.color .. " " .. loop .. " " .. d.name)
    -- A lost line must not keep the save open.
    later({}, WAIT_SECONDS + #queue * SEND_GAP, function()
      if pendingNew == pending then
        pendingNew = nil
        notify("Could not save the route " .. d.name .. ". Try again.")
        askList(1)
      end
    end)
  else
    local route = routes[d.id]
    if route == nil then
      notify("That route is gone.")
      return
    end
    route.name, route.color, route.looped = d.name, d.color, d.looped
    ask("set", "!route set " .. d.id .. " " .. d.color .. " " .. loop .. " " .. (route.shown and 1 or 0) .. " " .. d.name)
    sendPoints(d.id, points, d.name)
  end
  changed()
end

local function onCancel()
  endEdit()
  changed()
end

local function onUndo()
  if draft == nil or #draft.undo == 0 then return end
  draft.points = table.remove(draft.undo)
  draft.moving = nil
  if draft.insertAt ~= nil and draft.insertAt > #draft.points then draft.insertAt = nil end
  editChanged()
end

local function onLoop()
  if draft == nil then return end
  draft.looped = not draft.looped
  editChanged()
end

local function onRename()
  if draft == nil then return end
  openPopup({ kind = "rename" })
end

local function pickColor(index)
  if draft == nil then return end
  draft.color = index
  editChanged()
end

local function pickIcon(icon)
  if draft == nil then return end
  draft.icon = icon
  editChanged()
end

function buildBar()
  local made = { parts = {}, swatches = {} }
  local f = frame(root, UiAnchors(0.5, 0, 0.5, 0), -BAR_W / 2, 20, BAR_W / 2, 20 + BAR_H)
  if f == nil then return nil end
  table.insert(made.parts, f)
  local anchor = UiAnchors(0, 0, 0, 0)
  made.title = text(f, "Title", anchor, 30, 14, BAR_W - 30, 56, 30)
  made.hint = text(f, "Description", anchor, 30, 58, BAR_W - 30, 92, 22)
  -- The colours: dots with invisible buttons over them.
  for index, color in ipairs(COLORS) do
    local left = 30 + (index - 1) * (SWATCH + SWATCH_GAP)
    local swatch = image(f, CIRCLE_SPRITE)
    if swatch ~= nil then
      place(swatch, anchor, left, 116, left + SWATCH, 116 + SWATCH)
      made.swatches[index] = swatch
    end
    overlay(f, anchor, left, 116, SWATCH, SWATCH, color.name, function() pickColor(index - 1) end)
  end
  -- The icon new waypoints get: a dot, then the icons.
  made.iconLabel = text(f, "Description", anchor, 30, 182, 330, 222, 22)
  setLabel(made.iconLabel, "Icon for new waypoints:")
  made.icons = {}
  for icon = 0, #ICONS do
    local left = 340 + icon * (SWATCH + SWATCH_GAP)
    local swatch = image(f, iconPath(icon) or CIRCLE_SPRITE)
    if swatch ~= nil then
      local inset = (icon == 0) and 10 or 0
      place(swatch, anchor, left + inset, 180 + inset, left + SWATCH - inset, 180 + SWATCH - inset)
      made.icons[icon] = swatch
    end
    local label = (icon == 0) and "Dot" or ICONS[icon].name
    overlay(f, anchor, left, 180, SWATCH, SWATCH, label, function() pickIcon(icon) end)
  end
  local x = 30 + #COLORS * (SWATCH + SWATCH_GAP) + 20
  made.rename = cloneButton(f, anchor, x, 112, 150, 48, "Rename", onRename)
  made.loop = cloneButton(f, anchor, x + 160, 112, 170, 48, "Loop: Off", onLoop)
  made.undo = cloneButton(f, anchor, x + 340, 112, 120, 48, "Undo", onUndo)
  made.save = cloneButton(f, anchor, x + 470, 112, 120, 48, "Save", onSave)
  made.cancel = cloneButton(f, anchor, x + 600, 112, 120, 48, "Cancel", onCancel)
  if made.save == nil then return nil end
  pcall(function() made.save:SetButtonStyle(made.save.BUTTON_STYLE_CTA) end)
  showParts(made.parts, false)
  return made
end

---------------------------------------------------------------------------------------------
-- The waypoint menu (edit mode).

local function onMove()
  local index = menuIndex
  closeMenu()
  if draft == nil or index == nil then return end
  draft.moving = index
  editChanged()
end

local function onInsertAfter()
  local index = menuIndex
  closeMenu()
  if draft == nil or index == nil then return end
  -- After the last one is the end again.
  draft.insertAt = (index < #draft.points) and index or nil
  editChanged()
end

local function onSetIcon()
  local index = menuIndex
  closeMenu()
  if draft == nil or index == nil or draft.points[index] == nil then return end
  pushUndo()
  draft.points[index].icon = draft.icon or 0
  editChanged()
end

local function onRemove()
  local index = menuIndex
  closeMenu()
  if draft == nil or index == nil or draft.points[index] == nil then return end
  pushUndo()
  table.remove(draft.points, index)
  if draft.insertAt ~= nil then
    if draft.insertAt >= index then draft.insertAt = draft.insertAt - 1 end
    if draft.insertAt < 1 or draft.insertAt >= #draft.points then draft.insertAt = nil end
  end
  editChanged()
end

function buildMenu()
  local made = { parts = {} }
  local blocker = overlay(root, STRETCH, 0, 0, 10, 10, nil, function()
    closeMenu()
    drawMap()
  end)
  if blocker ~= nil then
    place(blocker.entityId, STRETCH, -2000, -2000, 2000, 2000)
    table.insert(made.parts, blocker.entityId)
  end
  local f = cloneFrom(POPUP_CANVAS, "FrameMultiBg", root)
  if f == nil then return nil end
  table.insert(made.parts, f)
  local corner = UiAnchors(0, 0, 0, 0)
  place(f, corner, 0, 0, MENU_W, MENU_H)
  made.frame = f
  made.move = cloneButton(f, corner, 12, 12, MENU_W - 24, MENU_ROW - 6, "Move", onMove)
  made.insert = cloneButton(f, corner, 12, 12 + MENU_ROW, MENU_W - 24, MENU_ROW - 6, "Insert After", onInsertAfter)
  made.icon = cloneButton(f, corner, 12, 12 + 2 * MENU_ROW, MENU_W - 24, MENU_ROW - 6, "Use Picked Icon", onSetIcon)
  made.remove = cloneButton(f, corner, 12, 12 + 3 * MENU_ROW, MENU_W - 24, MENU_ROW - 6, "Remove", onRemove)
  if made.move == nil or made.remove == nil then return nil end
  showParts(made.parts, false)
  return made
end

local function openMenu(index)
  if ui.menu == nil then return end
  menuIndex = index
  local x, y = nil, nil
  pcall(function()
    local cursor = CursorBus.Broadcast.GetCursorPosition()
    local point = UiTransformBus.Event.ViewportPointToLocalPoint(root, cursor)
    local width = UiTransform2dBus.Event.GetLocalWidth(root)
    local height = UiTransform2dBus.Event.GetLocalHeight(root)
    x, y = point.x + 6, point.y + 6
    if x + MENU_W > width then x = point.x - MENU_W - 6 end
    if y + MENU_H > height then y = point.y - MENU_H - 6 end
  end)
  if x == nil then
    place(ui.menu.frame, CENTER, -MENU_W / 2, -MENU_H / 2, MENU_W / 2, MENU_H / 2)
  else
    place(ui.menu.frame, UiAnchors(0, 0, 0, 0), x, y, x + MENU_W, y + MENU_H)
  end
  showParts(ui.menu.parts, true)
  drawMap()
end

-- The draft's waypoint nearest the cursor, within CLICK_RADIUS viewport pixels.
local function waypointAtCursor()
  if draw == nil or draw.editDots == nil then return nil end
  local okCursor, cursor = pcall(function() return CursorBus.Broadcast.GetCursorPosition() end)
  if not okCursor or cursor == nil then return nil end
  local best, bestDistance = nil, CLICK_RADIUS
  for index, id in pairs(draw.editDots) do
    local ok, at = pcall(function() return UiTransformBus.Event.GetViewportPosition(id) end)
    if ok and at ~= nil then
      local dx, dy = at.x - cursor.x, at.y - cursor.y
      local distance = math.sqrt(dx * dx + dy * dy)
      if distance <= bestDistance then best, bestDistance = index, distance end
    end
  end
  return best
end

local function cursorPoint(m)
  local position = m:GetCursorWorldPosition()
  if position == nil then return nil end
  local function clamp(v) return math.max(0, math.min(MAP_EXTENT, math.floor(v + 0.5))) end
  local p = { x = clamp(position.x), y = clamp(position.y), icon = 0 }
  if not inBounds(p) then return nil end
  return p
end

function editRightClick(m)
  local p = cursorPoint(m)
  if draft.moving ~= nil then
    if p ~= nil then
      pushUndo()
      p.icon = draft.points[draft.moving].icon or 0
      draft.points[draft.moving] = p
    end
    draft.moving = nil
    editChanged()
    return
  end
  local index = waypointAtCursor()
  if index ~= nil then
    openMenu(index)
    return
  end
  if p == nil then return end
  if #draft.points >= MAX_POINTS then
    notify("A route has at most " .. MAX_POINTS .. " waypoints.")
    return
  end
  pushUndo()
  p.icon = draft.icon or 0
  if draft.insertAt ~= nil then
    table.insert(draft.points, draft.insertAt + 1, p)
    draft.insertAt = draft.insertAt + 1
  else
    table.insert(draft.points, p)
  end
  editChanged()
end
end

---------------------------------------------------------------------------------------------
-- The panel.

local function panelItems()
  local list = {}
  for _, offer in ipairs(sorted(offers)) do
    table.insert(list, { offer = offer, label = offer.from .. " shared: " .. offer.name,
      color = offer.color, buttons = { "Accept", "Decline" } })
  end
  for _, route in ipairs(sorted(routes)) do
    local ready = #route.points == route.count
    table.insert(list, { route = route,
      label = route.name .. " (" .. route.count .. (ready and "" or ", loading") .. ")",
      color = route.color,
      buttons = { route.shown and "Hide" or "Show", "Edit", "Share",
        confirmDelete == route.id and "Sure?" or "Delete" } })
  end
  return list
end

local function pageCount(list)
  return math.max(1, math.ceil(#list / ROWS))
end

local function rowItem(row)
  local list = panelItems()
  page = math.max(1, math.min(page, pageCount(list)))
  return list[(page - 1) * ROWS + row]
end

local function onRowButton(row, which)
  local item = rowItem(row)
  if item == nil then return end
  if item.offer ~= nil then
    local id = item.offer.id
    if which == 1 then
      if routeCount() >= MAX_ROUTES then
        notify("You can keep at most " .. MAX_ROUTES .. " routes.")
        return
      end
      table.insert(pendingAccept, id)
      ask("accept", "!route accept " .. id)
    else
      ask("decline", "!route decline " .. id)
    end
    return
  end
  local route = item.route
  if which == 1 then
    route.shown = not route.shown
    ask("show", "!route show " .. route.id .. " " .. (route.shown and 1 or 0))
    changed()
  elseif which == 2 then
    startEdit(route)
  elseif which == 3 then
    if route.count < 2 then
      notify("A route needs 2 waypoints or more to be shared.")
      return
    end
    openPopup({ kind = "share", route = route })
  else
    if confirmDelete == route.id then
      confirmDelete = nil
      ask("del", "!route del " .. route.id)
    else
      confirmDelete = route.id
      local id = route.id
      later({}, CONFIRM_SECONDS, function()
        if confirmDelete == id then
          confirmDelete = nil
          if refreshPanel ~= nil then refreshPanel() end
        end
      end)
    end
    if refreshPanel ~= nil then refreshPanel() end
  end
end

-- The game's slide for its map panels (TerritoryStandingsPane SetVisibility): in from x -600
-- over 0.3 s, fading in; out over 0.5 s, fading out in 0.2 s, then hidden.
local function slidePanel(p, open)
  local tweener = nil
  pcall(function() tweener = ui.tab.ScriptedEntityTweener end)
  local home = ui.navbarWidth or 0
  if tweener == nil then
    showParts(p.parts, open)
    pcall(function() UiTransformBus.Event.SetLocalPositionX(p.frame, home) end)
    return
  end
  if open then
    showParts(p.parts, true)
    pcall(function()
      tweener:Play(p.frame, 0.3, { opacity = 0 }, { opacity = 1, ease = "QuadOut" })
      tweener:Play(p.frame, 0.3, { x = -600 }, { x = home, ease = "QuadOut" })
    end)
  else
    -- The game's panel fades out in 0.2 s while it slides. Ours can fade only with a fader;
    -- without one it slides out in those 0.2 s instead, so it is gone as soon.
    local fades = false
    pcall(function() fades = UiFaderBus.Event.GetFadeValue(p.frame) ~= nil end)
    local ok = pcall(function()
      if fades then
        tweener:Play(p.frame, 0.2, { opacity = 1 }, { opacity = 0, ease = "QuadOut" })
      end
      tweener:Play(p.frame, fades and 0.5 or 0.2, { x = home }, { x = -600, ease = "QuadOut",
        onComplete = function()
          if not p.shown then showParts(p.parts, false) end
        end })
    end)
    if not ok then showParts(p.parts, false) end
  end
end

refreshPanel = function()
  if ui == nil then return end
  if ui.tab ~= nil then
    pcall(function() ui.tab:SetTooltip("Routes (" .. routeCount() .. "/" .. MAX_ROUTES .. ")") end)
  end
  local p = ui.panel
  if p == nil then return end
  local open = ui.panelOpen and draft == nil
  if open ~= (p.shown or false) then
    p.shown = open
    -- Into edit mode it goes at once, so the map is clear to draw on.
    if not open and draft ~= nil then showParts(p.parts, false) else slidePanel(p, open) end
  end
  if not open then return end
  local list = panelItems()
  local pages = pageCount(list)
  page = math.max(1, math.min(page, pages))
  setLabel(p.title, "ROUTES (" .. routeCount() .. "/" .. MAX_ROUTES .. ")")
  setLabel(p.sub, "Lines through waypoints for your node and chest runs. Share them with your group.")
  setLabel(p.empty, (#list == 0) and (loaded and "No routes yet. Press New Route." or "Loading your routes...") or "")
  for row, made in ipairs(p.rows) do
    local item = list[(page - 1) * ROWS + row]
    enable(made.label, item ~= nil)
    for which, button in ipairs(made.buttons) do
      local label = item and item.buttons[which]
      enable(button.entityId, label ~= nil)
      if label ~= nil then setText(button, label) end
    end
    if item ~= nil then setLabel(made.label, item.label, colorOf(item.color)) end
  end
  setLabel(p.pageText, page .. " / " .. pages)
  enable(p.prev and p.prev.entityId, pages > 1)
  enable(p.next and p.next.entityId, pages > 1)
  enable(p.pageText, pages > 1)
end

local build                  -- below: makes the tab, the panel, the bar, the menu and the popup

-- The side bar tab and the panel; only `build` and `onPoll` leave this block.
do
local PANEL_W = 546                 -- as the map's slide-out panels (FiltersContainer)
local ROW_H = 80                    -- a route's name, then its buttons
local NEW_TOP = 248                 -- under the divider, where the Territories list starts
local ROWS_TOP = 306
local TAB_STEP = 96                 -- the side bar's tabs are this far apart (MapMenu:UpdateButtons)
local PANEL_TYPE = "ProjectNPRoutes"  -- our panel's type in the map's OnShowPanel
local paintGlyph               -- below: colours the tab's drawn icon

-- The copied background (FrameMultiBg) in the game's side panel style, as its panels set theirs
-- (TerritoryStandingsPane: SetFrameStyle(FRAME_STYLE_SIDE_PANEL_LEFT)). Its OnInit sets its
-- default style, so this is done again each time the panel opens.
local function styleFrame(id)
  if id == nil then return end
  pcall(function()
    local frameBg = map.registrar:GetEntityTable(id)
    frameBg:SetFrameStyle(frameBg.FRAME_STYLE_SIDE_PANEL_LEFT)
  end)
end

-- Our panel shown or hidden, and our tab marked to match. The game's panels and tabs follow
-- the map's own OnShowPanel, which onShowPanel below hears too.
local function setPanelOpen(on)
  if ui == nil then return end
  if on and draft ~= nil then return end
  if on and not ui.panelOpen then
    -- Routes shared with the player may have come while the panel was shut.
    enqueue("!route offers")
  end
  ui.panelOpen = on
  if on and ui.panel ~= nil then styleFrame(ui.panel.frameBg) end
  -- MapMenuButton: SetSelected() takes no argument and always selects; SetUnselected() lets go.
  if ui.tab ~= nil then
    pcall(function() if on then ui.tab:SetSelected() else ui.tab:SetUnselected() end end)
  end
  if not on and ui.tab ~= nil then
    -- A selected tab skips its hover end (MapMenuButton OnUnfocus), and SetUnselected()
    -- leaves the hover glow: the glow goes here, and our icon's hover with it.
    ui.tabHover = false
    pcall(function()
      local glow = ui.tab.Properties.ButtonFocusGlow
      local ok = pcall(function()
        ui.tab.ScriptedEntityTweener:Play(glow, 0.12, { opacity = 0, ease = "QuadIn" })
      end)
      if not ok then UiFaderBus.Event.SetFadeValue(glow, 0) end
    end)
  end
  if paintGlyph ~= nil then paintGlyph() end
  refreshPanel()
end

local function onTab()
  -- As the game's tabs: pressing the open panel's tab again does nothing; the < diamond or
  -- another tab closes it.
  if ui.panelOpen then return end
  -- The game's panels close and their tabs let go, as when one of theirs opens.
  local sent = pcall(function() DynamicBus.Map.Broadcast.OnShowPanel(PANEL_TYPE) end)
  if not sent or not ui.mapBus then setPanelOpen(true) end
end

-- The map's DynamicBus.Map handler: another panel opened (or ours, through onTab).
local mapHandler = {}
function mapHandler:OnShowPanel(panelType)
  pcall(setPanelOpen, panelType == PANEL_TYPE)
end

-- The game's panels, by name: ours closes when one of them shows (in case the map's
-- OnShowPanel does not reach us).
local GAME_PANELS = { "ObjectivesLocationListContainer", "CompaniesAtWarContainer",
  "SettlementWarsContainer", "TerritoryStandingsContainer", "FiltersContainer" }

-- One that turns on while ours is open; one still fading out as ours opens does not count.
local function closeIfOtherPanel()
  if ui == nil or ui.gamePanels == nil then return end
  ui.panelWasOn = ui.panelWasOn or {}
  for _, id in ipairs(ui.gamePanels) do
    local ok, on = pcall(function() return UiElementBus.Event.IsEnabled(id) end)
    on = ok and on
    local key = tostring(id)
    if on and not ui.panelWasOn[key] and ui.panelOpen then setPanelOpen(false) end
    ui.panelWasOn[key] = on
  end
end

-- The side bar's elements: { bar, wars, filters, model }, found by name; `model` is the
-- Territories panel, which ours looks like (the Filters panel when there is none).
local function sideBar()
  local found = {}
  pcall(function()
    local menu = UiCanvasBus.Event.FindElementByName(map.canvasId, "MapMenuContainer")
    if menu == nil or not menu:IsValid() then return end
    local bar = UiElementBus.Event.FindDescendantByName(menu, "ButtonContainer")
    if bar == nil or not bar:IsValid() then return end
    found.bar = bar
    found.wars = UiElementBus.Event.FindChildByName(bar, "CompaniesAtWarButton")
    found.filters = UiElementBus.Event.FindChildByName(bar, "FilterButton")
    found.panels = {}
    for _, name in ipairs(GAME_PANELS) do
      local id = UiElementBus.Event.FindDescendantByName(menu, name)
      if id ~= nil and id:IsValid() then table.insert(found.panels, id) end
    end
    found.model = UiElementBus.Event.FindDescendantByName(menu, "TerritoryStandingsContainer")
    if found.model == nil or not found.model:IsValid() then
      found.model = UiElementBus.Event.FindDescendantByName(menu, "FiltersContainer")
    end
  end)
  return found
end

local function valid(id)
  return id ~= nil and id:IsValid()
end

-- Our tab sits where the game puts the Filters tab, and the Filters tab one step lower.
-- MapMenu:UpdateButtons() lays the bar out again from time to time; this undoes it.
local function placeTab()
  if ui == nil or ui.tab == nil or not valid(ui.filtersTab) then return end
  pcall(function()
    -- Filters not where we last put it: the game laid the bar out (or this is the first
    -- time), so its place is ours and Filters goes a step lower.
    local filtersY = UiTransformBus.Event.GetLocalPositionY(ui.filtersTab)
    if ui.movedFiltersY ~= nil and math.abs(filtersY - ui.movedFiltersY) <= 0.5 then return end
    UiTransformBus.Event.SetLocalPositionY(ui.tab.entityId, filtersY)
    UiTransformBus.Event.SetLocalPositionY(ui.filtersTab, filtersY + TAB_STEP)
    ui.movedFiltersY = filtersY + TAB_STEP
  end)
end

-- A copy of the Wars tab, between it and Filters: the game's own tab, so it looks and presses
-- like the others.
-- The tab's icon, drawn: a route (a line through four dots) in the tab's icon colour, sharp at
-- any size. The game has no route icon, and the bundle cannot add images.
local GLYPH_POINTS = { { -22, 16 }, { -7, -8 }, { 8, 8 }, { 23, -16 } }
local GLYPH_LINE = 4
local GLYPH_DOT = 11

local function glyphColor(focus)
  local c = nil
  pcall(function() c = focus and ui.tab.iconColorFocus or ui.tab.iconColorUnfocus end)
  return c or (focus and Color(0.93, 0.86, 0.71, 1) or Color(0.7, 0.62, 0.5, 1))
end

paintGlyph = function()
  if ui == nil or ui.glyph == nil then return end
  local c = glyphColor(ui.panelOpen or ui.tabHover)
  for _, id in ipairs(ui.glyph) do pcall(function() UiImageBus.Event.SetColor(id, c) end) end
end

local function buildGlyph(parent)
  local parts = {}
  for i = 1, #GLYPH_POINTS - 1 do
    local a, b = GLYPH_POINTS[i], GLYPH_POINTS[i + 1]
    local dx, dy = b[1] - a[1], b[2] - a[2]
    local length = math.sqrt(dx * dx + dy * dy)
    local id = image(parent, "")
    if id ~= nil then
      local mx, my = (a[1] + b[1]) / 2, (a[2] + b[2]) / 2
      place(id, CENTER, mx - length / 2, my - GLYPH_LINE / 2, mx + length / 2, my + GLYPH_LINE / 2)
      pcall(function() UiTransformBus.Event.SetZRotation(id, math.deg(math.atan2(dy, dx))) end)
      table.insert(parts, id)
    end
  end
  for i, p in ipairs(GLYPH_POINTS) do
    local id = image(parent, CIRCLE_SPRITE)
    if id ~= nil then
      local half = (i == 1 or i == #GLYPH_POINTS) and (GLYPH_DOT + 3) / 2 or GLYPH_DOT / 2
      place(id, CENTER, p[1] - half, p[2] - half, p[1] + half, p[2] + half)
      table.insert(parts, id)
    end
  end
  return parts
end

onPoll = function()
  placeTab()
  closeIfOtherPanel()
end

local function buildTab(bar)
  if not valid(bar.bar) or not valid(bar.wars) or not valid(bar.filters) then return nil end
  local id = UiCanvasBus.Event.CloneElement(map.canvasId, bar.wars, bar.bar, bar.filters)
  if not valid(id) then return nil end
  UiElementBus.Event.SetIsEnabled(id, true)
  local tab = map.registrar:GetEntityTable(id)
  if tab == nil then return nil end
  -- Its own icon off; ours drawn in its place.
  pcall(function() UiElementBus.Event.SetIsEnabled(tab.Properties.ButtonIcon, false) end)
  ui.glyph = buildGlyph(id)
  pcall(function()
    tab:SetHoverStartCallback(function() ui.tabHover = true; paintGlyph() end, Routes)
    tab:SetHoverEndCallback(function() ui.tabHover = false; paintGlyph() end, Routes)
  end)
  pcall(function() tab:ShowCounter(false) end)
  pcall(function() tab:SetTooltip("Routes") end)
  pcall(function() tab:SetCallback(function() pcall(onTab) end, Routes) end)
  pcall(function() tab:SetUnselected() end)
  return tab
end

-- The Territories panel's look for ours, copied: its background (FrameMultiBg), its title, its
-- line of text, its divider, its overlay and its close diamond. Returns the copies' title and text.
local function panelLook(f, model)
  local parts = { FrameMultiBg = true, TitleContainer = true, SubText = true,
    DividerContainer = true, Overlay = true, ButtonClose = true }
  local title, sub, frameBg = nil, nil, nil
  if not valid(model) then return nil, nil, nil end
  pcall(function()
    local count = UiElementBus.Event.GetNumChildElements(model)
    for at = 0, count - 1 do
      local child = UiElementBus.Event.GetChild(model, at)
      local name = UiElementBus.Event.GetName(child)
      -- The panel has two SubTexts, one over the other: the first only.
      if parts[name] and not (name == "SubText" and sub ~= nil) then
        local copy = UiCanvasBus.Event.CloneElement(map.canvasId, child, f, EntityId())
        if valid(copy) then
          UiElementBus.Event.SetIsEnabled(copy, true)
          if name == "TitleContainer" then
            title = UiElementBus.Event.FindDescendantByName(copy, "TitleText")
          elseif name == "FrameMultiBg" then
            frameBg = copy
            styleFrame(copy)
          elseif name == "SubText" then
            sub = copy
          elseif name == "ButtonClose" then
            pcall(function()
              local button = map.registrar:GetEntityTable(copy)
              pcall(function() button:SetButtonStyle(button.BUTTON_STYLE_DIAMOND_BACK) end)
              button:SetCallback(function() setPanelOpen(false) end, Routes)
            end)
          end
        end
      end
    end
  end)
  return title, sub, frameBg
end

local function buildPanel(bar)
  local made = { parts = {}, rows = {} }
  local parent = root
  local model = bar.model
  pcall(function()
    if valid(model) then parent = UiElementBus.Event.GetParent(model) end
  end)
  -- The frame: where the game's panels slide out, with the Territories panel's place, size and
  -- background. Its pivot too, since the panels are put in place by their local position.
  local f = image(parent, "")
  if f == nil then return nil end
  made.frame = f
  table.insert(made.parts, f)
  -- Under the side bar, as the game's panels are (they come before ButtonContainer), so the
  -- tabs and their "new" diamonds are drawn over it.
  pcall(function()
    if valid(bar.bar) and UiElementBus.Event.GetParent(bar.bar) == parent then
      UiElementBus.Event.Reparent(f, parent, bar.bar)
    end
  end)
  local copied = false
  pcall(function()
    if not valid(model) then return end
    UiTransformBus.Event.SetPivot(f, UiTransformBus.Event.GetPivot(model))
    UiTransform2dBus.Event.SetAnchors(f, UiTransform2dBus.Event.GetAnchors(model), false, false)
    UiTransform2dBus.Event.SetOffsets(f, UiTransform2dBus.Event.GetOffsets(model))
    local sprite = UiImageBus.Event.GetSpritePathname(model)
    if sprite ~= nil and sprite ~= "" then
      UiImageBus.Event.SetSpritePathname(f, sprite)
      UiImageBus.Event.SetImageType(f, UiImageBus.Event.GetImageType(model))
      UiImageBus.Event.SetColor(f, UiImageBus.Event.GetColor(model))
      UiImageBus.Event.SetAlpha(f, UiImageBus.Event.GetAlpha(model))
    else
      UiImageBus.Event.SetAlpha(f, 0)
    end
    copied = true
  end)
  if not copied then
    pcall(function() UiTransformBus.Event.SetPivot(f, Vector2(0, 0.5)) end)
    place(f, UiAnchors(0, 0, 0, 1), 0, 0, PANEL_W, 0)
    local back = frame(f, STRETCH, 0, 0, 0, 0)
    if back == nil then return nil end
  end
  local corner = UiAnchors(0, 0, 0, 0)
  made.title, made.sub, made.frameBg = panelLook(f, model)
  if made.title == nil then made.title = text(f, "Title", corner, 50, 104, 496, 140, 30, eUiHAlign_Left) end
  if made.sub == nil then made.sub = text(f, "Description", corner, 50, 162, 496, 211, 22, eUiHAlign_Left) end
  made.new = cloneButton(f, corner, 50, NEW_TOP, 220, 44, "New Route", function() startEdit(nil) end)
  made.empty = text(f, "Description", corner, 50, ROWS_TOP, 496, ROWS_TOP + 50, 24, eUiHAlign_Left)
  local widths = { 104, 104, 104, 104 }
  for row = 1, ROWS do
    local top = ROWS_TOP + (row - 1) * ROW_H
    local line = { buttons = {} }
    line.label = text(f, "Description", corner, 50, top, 496, top + 30, 24, eUiHAlign_Left)
    local x = 50
    for which = 1, 4 do
      local button = cloneButton(f, corner, x, top + 32, widths[which], 40, "", function() onRowButton(row, which) end)
      if button ~= nil then table.insert(line.buttons, button) end
      x = x + widths[which] + 10
    end
    table.insert(made.rows, line)
  end
  local bottom = ROWS_TOP + ROWS * ROW_H + 4
  made.prev = cloneButton(f, corner, 73, bottom, 100, 44, "<", function()
    page = page - 1
    refreshPanel()
  end)
  made.pageText = text(f, "Description", corner, 183, bottom + 6, 363, bottom + 40, 24)
  made.next = cloneButton(f, corner, 373, bottom, 100, 44, ">", function()
    page = page + 1
    refreshPanel()
  end)
  -- Its parts are the frame (with everything in it).
  showParts(made.parts, false)
  return made
end

---------------------------------------------------------------------------------------------
-- The hooks (the map's copy).

build = function()
  CENTER = UiAnchors(0.5, 0.5, 0.5, 0.5)
  STRETCH = UiAnchors(0, 0, 1, 1)
  buttonSource = findButtonSource()
  if buttonSource == nil then return false end
  root = topOf(map.entityId)
  ui = { panelOpen = false }
  local bar = sideBar()
  local okTab, tab = pcall(buildTab, bar)
  if okTab and tab ~= nil then
    ui.tab = tab
    ui.filtersTab = bar.filters
    pcall(function() ui.navbarWidth = tab.UIStyle.MAP_NAVBAR_WIDTH end)
  else
    -- No side bar to join (the game changed it): a button at the bottom right instead.
    ui.fallback = cloneButton(root, UiAnchors(1, 1, 1, 1), -360, -110, 300, 46, "Routes", function()
      pcall(setPanelOpen, not ui.panelOpen)
    end)
    if ui.fallback == nil then return false end
  end
  if type(ui.navbarWidth) ~= "number" then ui.navbarWidth = 124 end
  local ok, made = pcall(buildPanel, bar)
  if ok then ui.panel = made end
  ok, made = pcall(buildBar)
  if ok then ui.bar = made end
  ok, made = pcall(buildMenu)
  if ok then ui.menu = made end
  ok, made = pcall(buildPopup)
  if ok then ui.popup = made end
  if ui.panel == nil or ui.bar == nil or ui.menu == nil or ui.popup == nil then return false end
  ui.gamePanels = bar.panels
  -- Told when any of the map's panels opens, as the game's panels are.
  pcall(function()
    ui.mapBus = DynamicBus.Map.Connect(ui.panel.frame, mapHandler)
  end)
  placeTab()
  return true
end
end

redraw = function()
  if not visible then return end
  if refreshPanel ~= nil then pcall(refreshPanel) end
  pcall(drawMap)
end

local function isWorldMap(m)
  local ok, yes = pcall(function()
    return m.sourceType == m.sourceTypes.Map and not m.Properties.IsRespawnMap
  end)
  return ok and yes
end

local function setVisible(m, on)
  if not isWorldMap(m) then return end
  map = m
  if not on then
    visible = false
    pollToken = pollToken + 1
    if draft ~= nil then
      endEdit()
      notify("Route changes dropped: the map closed before Save.")
    end
    closeMenu()
    closePopup()
    if ui ~= nil then
      ui.panelOpen = false
      if ui.panel ~= nil then showParts(ui.panel.parts, false) end
      if ui.tab ~= nil then pcall(function() ui.tab:SetUnselected() end) end
    end
    hideMap()
    return
  end
  if broken then return end
  if not built then
    local ok, made = pcall(build)
    if not ok or not made then
      broken = true
      return
    end
    built = true
    observeAnswers(m, true)
  end
  visible = true
  if onPoll ~= nil then pcall(onPoll) end
  if not loaded and (listing == nil or listing == 0) then
    listing = -1
    later({}, MAP_START_DELAY, function()
      if not loaded and listing == -1 then askList(1) end
    end)
  end
  redraw()
  startPoll()
end

-- MagicMap:SetIsVisible(isVisible), through the map markers module.
function Routes.SetVisible(m, on)
  local ok = pcall(setVisible, m, on)
  if not ok then broken = true end
end

local function rightClick(m)
  if not isWorldMap(m) or not built or broken then return false end
  map = m
  if popupMode ~= nil then return true end
  if draft == nil then return false end
  if menuIndex ~= nil then
    closeMenu()
    drawMap()
    return true
  end
  editRightClick(m)
  -- As the game's right-click ends.
  pcall(function() m:OnCameraReleased(m.Properties.RotateCameraHitzone) end)
  return true
end

-- MagicMap:MapRightClick(), through the map markers module: true when the click was ours (a
-- route is being edited), so the markers' menu and the game's waypoint stay away.
function Routes.RightClick(m)
  local ok, handled = pcall(rightClick, m)
  return ok and handled == true
end

return Routes
