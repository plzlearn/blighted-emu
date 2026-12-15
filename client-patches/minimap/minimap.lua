-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Project NP: a minimap on the HUD.
-- Module at a NEW path, lyshineui/projectnp/minimap.luac. This mod's part (made by
-- make_minimap_toml.py) hooks two shipped functions:
--   lyshineui/compass/compass.luac main/3, CompassScreen:UpdateShowIcons(), which the compass
--     runs when it starts (through its raid observer) and on game mode changes:
--     CompassReady(compass) first. The minimap is built in the compass's canvas, the HUD canvas
--     that already takes part in the HUD editor.
--   lyshineui/options/options.luac main/14, Options:SpawnList(list, content), which builds
--     each settings page's rows once: OptionsSpawnList(options, list, content) first, which
--     adds a Minimap section to the Gameplay page.
--
-- The map: the world map's own tiles, LyShineUI/WorldTiles/<world>/map_L<l>_Y<row>_X<col>.png
-- (lyshineui/worldmap/maptile.luac). Level l shows 0.25 * 2^(l-1) metres a pixel; its tiles are
-- 1024 px, 256 * 2^(l-1) metres, named by their south-west corner in 256 m steps (row 0 is the
-- south edge). The minimap picks the level nearest its own scale and draws the tiles around the
-- player in a mask (a copy of the compass's Mask) shaped by a sprite: the game's circle, or a
-- plain square.
--
-- Settings: Show, Shape (circle or square), Rotation (north up, or turning with the camera),
-- Size (pixels) and Range (metres from the centre to the edge). The options page and the
-- compass are separate canvases, each with its own copy of this module, so:
--   * the options page saves them with OptionsDataBus.SaveJson (ProjectNPMinimap) and tells the
--     compass's copy through the hidden channel ("[Minimap] <n> set <key> <value>");
--   * the compass's copy loads them with OptionsDataBus.LoadJson when it starts.
--
-- Position and scale: the HUD editor. The minimap carries a copy of the compass's
-- HudLayoutElementDraggable named ProjectNPMinimap, so edit mode lets the player drag it; the
-- game saves {x, y} in the custom layout (Hud.ActiveLayout.ProjectNPMinimap) and the minimap
-- applies it as the game's layout elements do (hudlayoutelement.luac).
local Minimap = {}

local Channel = RequireScript("LyShineUI.ProjectNP.Shared.HiddenChannel")
local PREFIX = "[Minimap]"
local SAVE_FILE = "ProjectNPMinimap"
local NODE = "Hud.LocalPlayer.Options.ProjectNP.Minimap."   -- the options rows' data nodes
local LAYOUT_NAME = "ProjectNPMinimap"
local LAYOUT_PATH = "Hud.ActiveLayout." .. LAYOUT_NAME

local WORLD_FOLDER = "LyShineUI/WorldTiles/NewWorld_VitaeEterna"
local WORLD_TILES = 56            -- tiles a side at level 1 (0..55)
local TILE_METRES = 256
local MAX_LEVEL = 7               -- the world map's maxZoom
local POOL = 16                   -- tile images

-- Our own images (minimap_images.py): a crisp 512-pixel disc and a soft-edged one.
local CIRCLE_SPRITE = "lyshineui/projectnp/minimap/disc.dds"
local GLOW_SPRITE = "lyshineui/projectnp/minimap/glow.dds"
local SQUARE_SPRITE = ""          -- no sprite: a plain rectangle
local PLAYER_SPRITE = "lyshineui/images/map/icon/player.dds"
local ARROW_SIZE = 24
local BORDER = 3                  -- pixels of frame outside the map, whatever its size
-- The frame, outside in, each at a fixed distance (pixels) outside the map's edge: soft glow
-- rings, a dark line, the gold band, a dark line against the map.
local GLOWS = {
  { out = 14, r = 1, g = 0.82, b = 0.5, a = 0.10 },
  { out = 9, r = 1, g = 0.82, b = 0.5, a = 0.18 },
  { out = 5, r = 1, g = 0.84, b = 0.55, a = 0.30 },
}
local FRAME = {
  { name = "outline", out = BORDER + 1, r = 0.04, g = 0.03, b = 0.02, a = 0.85 },
  { name = "border", out = BORDER, r = 0.80, g = 0.66, b = 0.40, a = 1 },
  { name = "inner", out = 1, r = 0.04, g = 0.03, b = 0.02, a = 0.7 },
}
local MARGIN_LEFT = 40              -- the default place: middle left
local ICON_POOL = 64                -- icon images on the map
local ROUTE_POOL = 96               -- route line images on the map (the map routes mod)
local ROUTE_LINE = 3                -- pixels
local ICON_SIZE = 20
-- The heading's sign on screen (Hud.LocalPlayer.PlayerHeading, radians; the compass uses
-- -heading). Flip here should the arrow or map turn the wrong way.
local HEADING_SIGN = -1

local DEFAULTS = { show = true, square = false, rotate = false, size = 220, range = 200 }
local LIMITS = { size = { 120, 400 }, range = { 50, 600 } }
local KEYS = { "show", "square", "rotate", "size", "range" }
local NODES = { show = "Show", square = "Square", rotate = "Rotate", size = "Size", range = "Range" }

local settings = nil
local drawIcons            -- below draw's helpers
local drawRoutes
local toRim

-- A trace of the compass copy's start, saved to ProjectNPMinimapLog_<account>.json next to the
-- settings (%APPDATA%/AGS/New World/savedata), while the minimap is new: the HUD side says
-- nothing on screen when it fails during the loading screen.
local TRACE_FILE = "ProjectNPMinimapLog"
local TRACE_MAX = 80
local traced = {}
local traceStart = nil

local function trace(text)
  if #traced >= TRACE_MAX then return end
  local t = 0
  pcall(function() t = os.clock() end)
  if traceStart == nil then traceStart = t end
  local line = string.format("%.2f %s", t - traceStart, tostring(text))
  line = string.gsub(line, '[%c\\"]', " ")
  table.insert(traced, '"' .. line .. '"')
  pcall(function()
    OptionsDataBus.Broadcast.SaveJson('{"log":[' .. table.concat(traced, ",") .. "]}", TRACE_FILE)
  end)
end

local function idText(id)
  if id == nil then return "nil" end
  local ok, text = pcall(function() return tostring(id) end)
  return ok and text or "?"
end

---------------------------------------------------------------------------------------------
-- Settings.

local function copyDefaults()
  local s = {}
  for key, value in pairs(DEFAULTS) do s[key] = value end
  return s
end

local function clamp(key, value)
  local limits = LIMITS[key]
  if limits == nil then return value end
  value = math.floor(value + 0.5)
  if value < limits[1] then return limits[1] end
  if value > limits[2] then return limits[2] end
  return value
end

-- `value` as the setting's type, or nil.
local function parse(key, text)
  if type(DEFAULTS[key]) == "boolean" then
    if text == "true" or text == true then return true end
    if text == "false" or text == false then return false end
    return nil
  end
  local n = tonumber(text)
  if n == nil then return nil end
  return clamp(key, n)
end

local function encode(s)
  local parts = {}
  for _, key in ipairs(KEYS) do
    table.insert(parts, '"' .. key .. '":' .. tostring(s[key]))
  end
  return "{" .. table.concat(parts, ",") .. "}"
end

local function decode(text)
  local s = copyDefaults()
  if type(text) ~= "string" then return s end
  for _, key in ipairs(KEYS) do
    local raw = string.match(text, '"' .. key .. '"%s*:%s*([%w%.%-]+)')
    local value = raw and parse(key, raw)
    if value ~= nil then s[key] = value end
  end
  return s
end

local function load()
  local text = nil
  pcall(function() text = OptionsDataBus.Broadcast.LoadJson(SAVE_FILE) end)
  return decode(text)
end

local function save(s)
  pcall(function() OptionsDataBus.Broadcast.SaveJson(encode(s), SAVE_FILE) end)
end

---------------------------------------------------------------------------------------------
-- Helpers.

local CENTER = nil
local STRETCH = nil
local MIDDLE_LEFT = nil

local function anchors()
  if CENTER == nil then
    CENTER = UiAnchors(0.5, 0.5, 0.5, 0.5)
    STRETCH = UiAnchors(0, 0, 1, 1)
    MIDDLE_LEFT = UiAnchors(0, 0.5, 0, 0.5)
  end
end

local function enable(id, on)
  if id ~= nil then pcall(function() UiElementBus.Event.SetIsEnabled(id, on) end) end
end

local function place(id, a, left, top, right, bottom)
  pcall(function()
    UiTransform2dBus.Event.SetAnchors(id, a, false, false)
    UiTransform2dBus.Event.SetOffsets(id, UiOffsets(left, top, right, bottom))
  end)
end

local function findIn(id, name)
  local found = nil
  pcall(function() found = UiElementBus.Event.FindDescendantByName(id, name) end)
  if found ~= nil and found:IsValid() then return found end
  return nil
end

local function parentOf(id)
  local parent = nil
  pcall(function() parent = UiElementBus.Event.GetParent(id) end)
  if parent ~= nil and parent:IsValid() then return parent end
  return nil
end

local function topOf(id)
  local top = id
  for _ = 1, 64 do
    local parent = parentOf(top)
    if parent == nil then return top end
    top = parent
  end
  return top
end

local function sprite(id, path)
  pcall(function() UiImageBus.Event.SetSpritePathname(id, path) end)
end

local function color(id, r, g, b, a)
  pcall(function() UiImageBus.Event.SetColor(id, Color(r, g, b, a)) end)
end

local function rotate(id, degrees)
  pcall(function() UiTransformBus.Event.SetZRotation(id, degrees) end)
end

---------------------------------------------------------------------------------------------
-- The minimap (the compass's copy).

local compass = nil
local ui = nil         -- { holder, border, mask, background, rotor, tiles, arrow, north, draggable }
local position = nil   -- the player's, Vector3
local heading = 0      -- radians
local layout = nil     -- { x, y, scale } from the HUD editor

local function clone(source, parent)
  local id = UiCanvasBus.Event.CloneElement(compass.canvasId, source, parent, EntityId())
  if id == nil or not id:IsValid() then error("clone failed") end
  -- The sources fade in and out with the compass (PoiBg shows only near a point of
  -- interest): a copy starts as faded as its source was.
  pcall(function() UiFaderBus.Event.SetFadeValue(id, 1) end)
  return id
end

-- Each element from `id` up to the top: name, enabled, fade and viewport position.
local function describeUp(id)
  local parts = {}
  local at = id
  for _ = 1, 12 do
    if at == nil then break end
    local name, on, fade, where = "?", "?", "-", "?"
    pcall(function() name = UiElementBus.Event.GetName(at) end)
    pcall(function() on = tostring(UiElementBus.Event.IsEnabled(at)) end)
    pcall(function() fade = tostring(UiFaderBus.Event.GetFadeValue(at)) end)
    pcall(function()
      local p = UiTransformBus.Event.GetViewportPosition(at)
      where = string.format("%.0f,%.0f", p.x, p.y)
    end)
    table.insert(parts, name .. " on=" .. on .. " fade=" .. fade .. " at=" .. where)
    at = parentOf(at)
  end
  return table.concat(parts, " < ")
end

-- A plain image: a copy of the compass's PoiBg, stretched, without its look.
local function image(source, parent, path)
  local id = clone(source, parent)
  pcall(function() UiImageBus.Event.SetImageType(id, eUiImageType_Stretched) end)
  sprite(id, path or "")
  color(id, 1, 1, 1, 1)
  enable(id, true)
  return id
end

local function shown()
  if settings == nil or not settings.show then return false end
  -- Only the open world's tiles are known: hidden in dungeons, arenas and other game modes.
  local inMode = false
  pcall(function() inMode = compass.gameModeId ~= nil or compass.isInDungeon == true end)
  return not inMode
end

-- Where `id` is: its offsets, local position and viewport position, for the trace.
local function where(id)
  local text = ""
  pcall(function()
    local o = UiTransform2dBus.Event.GetOffsets(id)
    text = string.format("offsets %.0f,%.0f,%.0f,%.0f", o.left, o.top, o.right, o.bottom)
  end)
  pcall(function()
    local p = UiTransformBus.Event.GetLocalPosition(id)
    text = text .. string.format(" local %.0f,%.0f", p.x, p.y)
  end)
  pcall(function()
    local p = UiTransformBus.Event.GetViewportPosition(id)
    text = text .. string.format(" viewport %.0f,%.0f", p.x, p.y)
  end)
  pcall(function()
    text = text .. " on " .. tostring(UiElementBus.Event.IsEnabled(id))
  end)
  return text
end

local placeDefault          -- below
local function applyLayout()
  if ui == nil then return end
  -- x and y are the local position the HUD editor saved (its drag end reads it); with none
  -- saved (a preset layout, or never moved) the default place from applyShape stands.
  local x = layout ~= nil and tonumber(layout.x) or nil
  local y = layout ~= nil and tonumber(layout.y) or nil
  local scale = layout ~= nil and tonumber(layout.scale) or nil
  local t = {}
  local any = false
  if x ~= nil and y ~= nil then
    t.x, t.y = x, y
    any = true
  end
  if scale ~= nil and scale > 0 then
    t.scaleX, t.scaleY = scale, scale
    any = true
  end
  if any then
    pcall(function() compass.ScriptedEntityTweener:Set(ui.holder, t) end)
  end
  trace("layout: x " .. tostring(x) .. ", y " .. tostring(y) .. ", scale " .. tostring(scale)
    .. " -> " .. where(ui.holder))
  -- A saved place off the screen (one saved while the minimap was anchored elsewhere) would
  -- hide it for good: its centre must be on the screen, else the default place stands.
  if any then
    local off = false
    pcall(function()
      local p = UiTransformBus.Event.GetViewportPosition(ui.holder)
      local centre = UiTransformBus.Event.GetViewportPosition(topOf(ui.holder))
      off = p.x < 0 or p.y < 0 or p.x > centre.x * 2 or p.y > centre.y * 2
    end)
    if off then
      pcall(function() compass.ScriptedEntityTweener:Set(ui.holder, { x = 0, y = 0 }) end)
      placeDefault()
      trace("saved place off screen; default place: " .. where(ui.holder))
    end
  end
end

placeDefault = function()
  local size = settings.size
  place(ui.holder, MIDDLE_LEFT, MARGIN_LEFT, -size / 2, MARGIN_LEFT + size, size / 2)
end

local function applyShape()
  if ui == nil then return end
  local size = settings.size
  placeDefault()
  local shape = settings.square and SQUARE_SPRITE or CIRCLE_SPRITE
  for _, id in ipairs(ui.glows or {}) do
    sprite(id, settings.square and SQUARE_SPRITE or GLOW_SPRITE)
  end
  for _, id in ipairs(ui.frame or {}) do sprite(id, shape) end
  sprite(ui.mask, shape)
  color(ui.mask, 1, 1, 1, 1)
  sprite(ui.background, shape)
end

-- The tiles around the player, the arrow and the north mark.
---------------------------------------------------------------------------------------------
-- Icons: every source gives a list of { x, y, icon (sprite path), color (Color or nil) }.

-- Custom markers: the map markers mod's copy in this canvas (its compass hook loaded it), when
-- that mod is installed.
local markersModule = nil
local function customMarkers()
  if markersModule == nil then
    local ok, m = pcall(RequireScript, "LyShineUI.ProjectNP.MapMarkers")
    markersModule = (ok and type(m) == "table" and m.MinimapList ~= nil) and m or false
    trace("map markers mod: " .. (markersModule and "found" or "not found"))
  end
  if not markersModule then return {} end
  local ok, list = pcall(markersModule.MinimapList)
  return ok and list or {}
end

-- Route lines: the map routes mod's copy in this canvas (the map markers' compass hook hands it
-- the compass), when that mod is installed: { x1, y1, x2, y2, color (Color) } in metres.
local routesModule = nil
local function routeLines()
  if routesModule == nil then
    local ok, m = pcall(RequireScript, "LyShineUI.ProjectNP.MapRoutes")
    routesModule = (ok and type(m) == "table" and m.MinimapLines ~= nil) and m or false
    trace("map routes mod: " .. (routesModule and "found" or "not found"))
  end
  if not routesModule then return {} end
  local ok, list = pcall(routesModule.MinimapLines)
  return ok and list or {}
end

-- The map routes' waypoint icons: { x, y, icon (sprite path), size } in metres.
local function routeIcons()
  routeLines()
  if not routesModule or routesModule.MinimapIcons == nil then return {} end
  local ok, list = pcall(routesModule.MinimapIcons)
  return ok and list or {}
end

-- The map's other icons. Each source reads what the world map reads (minimap-map-icons notes:
-- the map's layers use data-layer paths, MapComponentBus getters and broadcast buses, all
-- reachable from this canvas), and follows the map's Filters pane where the map does
-- (Hud.LocalPlayer.Options.Map.ShouldShowFilter.<X>).
local ICON_PATHS = {
  waypoint = "LyShineUI/Images/Map/Icon/waypoint.dds",
  death = "LyShineUI/Images/Map/Icon/lastDeathPosition.dds",
  respawn = "LyShineUI/Images/Map/Icon/respawnPoint.dds",
  shrine = "lyShineui/images/map/icon/pois/sprit_shrine_bg.dds",
  owg = "LyShineUI/Images/OldWorldGuilds/MissionIcon.dds",
}
local HOME_TYPES = { Private = true, Camp = true, PermanentCamp = true }

local function node(path)
  local value = nil
  pcall(function() value = compass.dataLayer:GetDataFromNode(path) end)
  return value
end

-- x, y of a world position the map would show (it hides x or y <= 1).
local function xy(position)
  local x, y = nil, nil
  pcall(function() x, y = position.x, position.y end)
  if type(x) ~= "number" or type(y) ~= "number" or x <= 1 or y <= 1 then return nil end
  return x, y
end

local function filterOn(id)
  return node("Hud.LocalPlayer.Options.Map.ShouldShowFilter." .. id) ~= false
end

-- `edge`: kept on the minimap's rim, in its direction, when it is past the edge (quests and
-- pings, so the player always sees which way to go).
local function add(list, position, icon, colour, size, edge)
  local x, y = xy(position)
  if x == nil or icon == nil or icon == "" then return end
  table.insert(list, { x = x, y = y, icon = icon, color = colour, size = size, edge = edge })
end

local function style(name, index)
  local value = nil
  pcall(function()
    value = compass.UIStyle[name]
    if index ~= nil then value = value[index] end
  end)
  return value
end

-- A C++ list (1-based, with #) or a Lua array, as a Lua array.
local function items(list)
  local out = {}
  pcall(function()
    for at = 1, #list do table.insert(out, list[at]) end
  end)
  return out
end

-- Waypoints, the group, camps and houses, the death marker, attacks and guild turn-ins: the
-- data-layer paths the map's PositionalIcons watch.
local function playerMarkers()
  local list = {}
  local base = "Hud.LocalPlayer."
  add(list, node(base .. "DeathPosition"), ICON_PATHS.death, nil, 20)
  add(list, node(base .. "Guild.LastBuildableAttacked.Position"), ICON_PATHS.death,
    style("COLOR_RED"), 20)
  if node(base .. "OWGMissionTurnIn.Visible") then
    add(list, node(base .. "OWGMissionTurnIn.Position"), ICON_PATHS.owg, nil, 20)
  end
  local homes = tonumber(node(base .. "HomePoints.Count")) or 0
  for at = 0, homes do
    local path = base .. "HomePoints." .. at
    if HOME_TYPES[node(path .. ".Type") or ""] then
      add(list, node(path .. ".Position"), ICON_PATHS.respawn, nil, 20)
    end
  end
  add(list, node(base .. "WaypointPosition"), ICON_PATHS.waypoint, style("COLOR_GROUP_MEMBERS", 1), 22, true)
  -- Group members last, so they draw on top. The list holds the player too.
  local me = node(base .. "PlayerName")
  local members = tonumber(node(base .. "Group.MaxMembers")) or 5
  for at = 0, members do
    local path = base .. "Group.Members." .. at
    local name = node(path .. ".CharacterName")
    local slot = at > 0 and at or 1
    local colour = style("COLOR_GROUP_MEMBERS", slot)
    if type(name) == "string" and name ~= "" and name ~= me then
      add(list, node(path .. ".Waypoint"), ICON_PATHS.waypoint, colour, 18, true)
      add(list, node(path .. ".WorldPosition"), style("ICONS_GROUP_MEMBERS", slot) or ICON_PATHS.waypoint,
        colour, 20)
    end
  end
  return list
end

-- What the compass keeps for every marker added to it, in range or not: tracked quests, quest
-- givers, discovered points of interest and tracked entities. Its waypoint, camp and group
-- entries have no position (playerMarkers covers them).
local function compassMarkers()
  local list = {}
  local types = compass.iconTypes or {}
  local skip = {}
  for _, name in ipairs({ "Waypoint", "Respawn", "GroupWaypoint", "Death" }) do
    if types[name] ~= nil then skip[types[name]] = true end
  end
  local poisOn = filterOn("PointOfInterest")
  local tracked = {}
  for _, name in ipairs({ "TrackedObjective", "TrackedMainStoryObjective", "TrackedSeasonObjective" }) do
    if types[name] ~= nil then tracked[types[name]] = true end
  end
  for _, entry in ipairs(compass.markerIconData or {}) do
    local kind = entry.iconType
    if not skip[kind] and not (kind == types.PointOfInterest and not poisOn) then
      local icon = entry.imageFGPath
      if kind == types.PointOfInterest and not entry.isDiscovered and entry.isCharted
        and entry.unchartedFGPath ~= nil and entry.unchartedFGPath ~= "" then
        icon = entry.unchartedFGPath
      end
      local position = entry.position
      if entry.entityId ~= nil then
        pcall(function()
          position = Vector3(TransformBus.Event.GetWorldX(entry.entityId),
            TransformBus.Event.GetWorldY(entry.entityId), 0)
        end)
      end
      local size = kind == types.PointOfInterest and 24 or 22
      add(list, position, icon, entry.imageFGColor, size, tracked[kind] == true)
    end
  end
  return list
end

-- Shrines, settlements, outposts and forts: fixed for the session, read until the game has them
-- (Hud.LocalPlayer.LandmarkDataReady comes after login).
local landmarks = nil
local landmarksTried = -100
local function readLandmarks(now)
  if landmarks ~= nil and #landmarks.all > 0 then return landmarks end
  if now - landmarksTried < 10 then return landmarks end
  landmarksTried = now
  local found = { shrines = {}, settlements = {}, forts = {}, all = {} }
  pcall(function()
    for _, id in ipairs(items(MapComponentBus.Broadcast.GetFastTravelPointPOIIds())) do
      local position, icon = nil, nil
      pcall(function()
        position = MapComponentBus.Broadcast.GetFirstLandmarkByType(id,
          eTerritoryLandmarkType_FastTravelPoint).worldPosition
      end)
      pcall(function() icon = TerritoryDefinitionsDataManagerBus.Broadcast.GetTerritoryDefinition(id).mapIcon end)
      if icon == nil or icon == "" then icon = ICON_PATHS.shrine end
      add(found.shrines, position, icon, nil, 22)
    end
  end)
  local function capitals(getter, into)
    pcall(function()
      for _, capital in ipairs(items(MapComponentBus.Broadcast[getter]())) do
        add(into, capital.capitalPosition, capital.compassIconPath, nil, 28)
      end
    end)
  end
  capitals("GetSettlements", found.settlements)
  capitals("GetOutposts", found.settlements)
  capitals("GetClaims", found.forts)
  for _, group in ipairs({ found.shrines, found.settlements, found.forts }) do
    for _, item in ipairs(group) do table.insert(found.all, item) end
  end
  trace("landmarks: " .. #found.shrines .. " shrines, " .. #found.settlements .. " settlements, "
    .. #found.forts .. " forts")
  landmarks = found
  return landmarks
end

local function landmarkMarkers(now)
  local list = {}
  local found = readLandmarks(now)
  if found == nil then return list end
  local function take(group, filter)
    if not filterOn(filter) then return end
    for _, item in ipairs(group) do table.insert(list, item) end
  end
  take(found.settlements, "Settlements")
  take(found.forts, "Forts")
  take(found.shrines, "FastTravel")
  return list
end

-- World bosses and events: GlobalMapDataManagerNotificationBus, which re-sends everything on
-- RequestGlobalMapData (the map's GlobalMapEntitiesLayer does the same).
local bosses = {}
local bossHandler = nil
local bossBus = nil
local encounters = nil

local function bossIcon(data)
  if encounters == nil then
    local ok, m = pcall(RequireScript, "LyShineUI._Common.EncounterDataHandler")
    encounters = ok and m or false
  end
  if not encounters then return nil end
  local icon = nil
  pcall(function()
    local definition = TerritoryDefinitionsDataManagerBus.Broadcast.GetTerritoryDefinition(data.territoryId)
    icon = encounters:GetRecommendedIcons(data.spawnerTag, definition)
  end)
  return icon
end

local function setBoss(id, data)
  local x, y = xy(data and data.worldPosition)
  if x == nil then return end
  bosses[tostring(id)] = { x = x, y = y, icon = bossIcon(data), size = 26 }
end

local function connectBosses()
  if bossBus ~= nil then return end
  bossHandler = {
    OnGlobalMapDataAdded = function(_, id, data) pcall(setBoss, id, data) end,
    OnGlobalMapDataUpdated = function(_, id, data) pcall(setBoss, id, data) end,
    OnGlobalMapDataRemoved = function(_, id) bosses[tostring(id)] = nil end,
    OnGlobalMapDataCleared = function() bosses = {} end,
  }
  local ok = pcall(function()
    bossBus = GlobalMapDataManagerNotificationBus.Connect(bossHandler)
    GlobalMapDataManagerRequestBus.Broadcast.RequestGlobalMapData()
  end)
  trace("world bosses bus: " .. (ok and "connected" or "failed"))
end

local function bossMarkers()
  local list = {}
  for _, item in pairs(bosses) do
    if item.icon ~= nil and item.icon ~= "" then table.insert(list, item) end
  end
  return list
end

-- Drawn in this order: later ones on top.
local SOURCES = { routeIcons, landmarkMarkers, compassMarkers, bossMarkers, customMarkers, playerMarkers }
local REFRESH = 0.5           -- seconds between reading the sources again
local items_ = {}
local readAt = -100

local function allIcons()
  local now = 0
  pcall(function() now = os.clock() end)
  if now - readAt < REFRESH then return items_ end
  readAt = now
  local list = {}
  for _, source in ipairs(SOURCES) do
    local ok, got = pcall(source, now)
    if ok and type(got) == "table" then
      for _, item in ipairs(got) do table.insert(list, item) end
    end
  end
  items_ = list
  return items_
end

-- Every source's icons, placed around the player in the rotor (so they turn with the map) and
-- turned back so they stay upright. The mask hides those past the edge.
-- A point in the rotor (lx, ly) moved in along its direction from the player until it is inside
-- the minimap: within `reach` of the centre on a circle, or of each side on a square. The
-- rotor is turned by `mapTurn`, so the shape is checked where the point shows on screen
-- (turned as the N mark is: north (0, -1) shows at (sin a, -cos a)).
toRim = function(lx, ly, reach, mapTurn)
  local a = math.rad(mapTurn)
  local ca, sa = math.cos(a), math.sin(a)
  local sx, sy = lx * ca - ly * sa, lx * sa + ly * ca
  local far
  if settings.square then
    far = math.max(math.abs(sx), math.abs(sy))
  else
    far = math.sqrt(sx * sx + sy * sy)
  end
  if far <= reach or far == 0 then return lx, ly end
  local k = reach / far
  return lx * k, ly * k
end

drawIcons = function(px, py, mpp, size, mapTurn)
  local used = 0
  local limit = size * 0.75
  do
    for _, item in ipairs(allIcons()) do
      local lx = (item.x - px) / mpp
      local ly = -(item.y - py) / mpp
      local half = (item.size or ICON_SIZE) / 2
      if item.edge then
        lx, ly = toRim(lx, ly, size / 2 - half - 2, mapTurn)
      end
      if math.abs(lx) <= limit and math.abs(ly) <= limit and used < #ui.icons then
        used = used + 1
        local icon = ui.icons[used]
        if icon.sprite ~= item.icon then
          icon.sprite = item.icon
          sprite(icon.id, item.icon or "")
        end
        local c = item.color
        pcall(function() UiImageBus.Event.SetColor(icon.id, c or Color(1, 1, 1, 1)) end)
        place(icon.id, CENTER, lx - half, ly - half, lx + half, ly + half)
        rotate(icon.id, -mapTurn)
        enable(icon.id, true)
      end
    end
  end
  for at = used + 1, #ui.icons do
    if ui.icons[at].shown ~= false then
      enable(ui.icons[at].id, false)
    end
  end
end

-- The segment (x1, y1)-(x2, y2) cut to the square of half side `l` about the centre
-- (Liang-Barsky); nil when none of it is inside.
local function clip(x1, y1, x2, y2, l)
  local dx, dy = x2 - x1, y2 - y1
  local t0, t1 = 0, 1
  local edges = { { -dx, x1 + l }, { dx, l - x1 }, { -dy, y1 + l }, { dy, l - y1 } }
  for _, edge in ipairs(edges) do
    local p, q = edge[1], edge[2]
    if p == 0 then
      if q < 0 then return nil end
    else
      local t = q / p
      if p < 0 then
        if t > t1 then return nil end
        if t > t0 then t0 = t end
      else
        if t < t0 then return nil end
        if t < t1 then t1 = t end
      end
    end
  end
  return x1 + t0 * dx, y1 + t0 * dy, x1 + t1 * dx, y1 + t1 * dy
end

-- The map routes' lines, in the rotor under the icons: each a thin image from one end to the
-- other, turned along it. They turn with the map, and the mask cuts them to its circle or
-- square as it does the tiles.
drawRoutes = function(px, py, mpp, size)
  local used = 0
  local pool = ui.routes or {}
  -- The square the rotor can show when turned, and some more.
  local reach = size * 0.75
  for _, line in ipairs(routeLines()) do
    if used >= #pool then break end
    local x1, y1, x2, y2 = clip((line.x1 - px) / mpp, -(line.y1 - py) / mpp,
      (line.x2 - px) / mpp, -(line.y2 - py) / mpp, reach)
    if x1 ~= nil then
      local dx, dy = x2 - x1, y2 - y1
      local length = math.sqrt(dx * dx + dy * dy)
      if length >= 1 then
        used = used + 1
        local id = pool[used]
        local cx, cy = (x1 + x2) / 2, (y1 + y2) / 2
        pcall(function() UiImageBus.Event.SetColor(id, line.color or Color(1, 1, 1, 0.9)) end)
        place(id, CENTER, cx - length / 2, cy - ROUTE_LINE / 2, cx + length / 2, cy + ROUTE_LINE / 2)
        rotate(id, math.deg(math.atan2(dy, dx)))
        enable(id, true)
      end
    end
  end
  for at = used + 1, #pool do enable(pool[at], false) end
end

local draws = 0
local function draw()
  if ui == nil then return end
  local on = shown()
  enable(ui.holder, on)
  draws = draws + 1
  if draws <= 3 then
    local mode, dungeon = nil, nil
    pcall(function() mode, dungeon = compass.gameModeId, compass.isInDungeon end)
    trace("draw " .. draws .. ": shown " .. tostring(on) .. " (show " .. tostring(settings.show)
      .. ", gameModeId " .. tostring(mode) .. ", isInDungeon " .. tostring(dungeon)
      .. "), position " .. (position and (tostring(position.x) .. "," .. tostring(position.y)) or "nil"))
  end
  if not on or position == nil then return end
  local size = settings.size
  local mpp = settings.range / (size / 2)        -- metres a pixel
  local level = 1
  while level < MAX_LEVEL and 0.25 * 2 ^ level <= mpp do level = level + 1 end
  local step = 2 ^ (level - 1)                   -- 256 m units a tile
  local span = TILE_METRES * step                -- metres a tile
  local px, py = position.x, position.y
  local pixels = span / mpp
  local reach = (size / 2) * mpp * 1.5           -- covers the corners when the map turns
  local fromX = math.max(0, math.floor((px - reach) / span))
  local toX = math.min(math.floor((WORLD_TILES - 1) / step), math.floor((px + reach) / span))
  local fromY = math.max(0, math.floor((py - reach) / span))
  local toY = math.min(math.floor((WORLD_TILES - 1) / step), math.floor((py + reach) / span))
  local used = 0
  for ix = fromX, toX do
    for iy = fromY, toY do
      used = used + 1
      local tile = ui.tiles[used]
      if tile == nil then break end
      local tx, ty = ix * step, iy * step
      local key = level .. ":" .. tx .. ":" .. ty
      if tile.key ~= key then
        tile.key = key
        -- Lower-case: the same file (the paks ignore case), but not the world map's path, so
        -- not the world map's copy of the image. Sharing it broke the world map: its tiles
        -- went blank zoomed in near the player and its zoom drifted off the cursor.
        local path = string.lower(string.format("%s/map_L%d_Y%03d_X%03d.png", WORLD_FOLDER, level, ty, tx))
        local exists = false
        pcall(function() exists = UiImageBus.Event.SetSpritePathnameIfExists(tile.id, path) end)
        tile.exists = exists and true or false
      end
      local cx = tx * TILE_METRES + span / 2
      local cy = ty * TILE_METRES + span / 2
      local lx = (cx - px) / mpp
      local ly = -(cy - py) / mpp
      place(tile.id, CENTER, lx - pixels / 2, ly - pixels / 2, lx + pixels / 2, ly + pixels / 2)
      enable(tile.id, tile.exists)
    end
  end
  for at = used + 1, #ui.tiles do
    enable(ui.tiles[at].id, false)
  end
  if draws <= 3 then
    local found = 0
    for at = 1, math.min(used, #ui.tiles) do
      if ui.tiles[at].exists then found = found + 1 end
    end
    trace("tiles: level " .. level .. ", " .. used .. " placed, " .. found .. " loaded, first "
      .. tostring(ui.tiles[1].key))
  end
  local degrees = math.deg(heading) * HEADING_SIGN
  local mapTurn = settings.rotate and -degrees or 0
  rotate(ui.rotor, mapTurn)
  rotate(ui.arrow, settings.rotate and 0 or degrees)
  pcall(drawRoutes, px, py, mpp, size)
  drawIcons(px, py, mpp, size, mapTurn)
  -- The north mark, on the edge where north is: the circle's, or the square's (out along the
  -- same direction until it meets a side).
  local half = size / 2 - 10
  local angle = math.rad(mapTurn)
  local dx, dy = math.sin(angle), -math.cos(angle)
  local reach = half
  if settings.square then reach = half / math.max(math.abs(dx), math.abs(dy)) end
  local nx, ny = dx * reach, dy * reach
  place(ui.north, CENTER, nx - 12, ny - 12, nx + 12, ny + 12)
end

local function apply(key, value)
  local parsed = parse(key, value)
  if parsed == nil then return end
  settings[key] = parsed
  trace("set " .. key .. " " .. tostring(parsed))
  if key == "square" or key == "size" then
    applyShape()
    -- Setting the size sets the offsets, which moved the minimap back to its default place.
    applyLayout()
  end
  draw()
end

-- "[Minimap] <n> set <key> <value>" from the options page.
local function onLine(line)
  local key, value = string.match(line, "^%[Minimap%] %d+ set (%a+) (%S+)")
  if key ~= nil and NODES[key] ~= nil then apply(key, value) end
end

-- Why the last build failed, said once in a notification (see compassReady).
local problem = nil

-- An element of the compass's canvas by name: the canvas's own search, else a search under the
-- top element, else the top element itself (HudWindow is the canvas's top element, which a
-- search under it never finds).
local function element(c, top, name)
  local found = nil
  pcall(function() found = UiCanvasBus.Event.FindElementByName(c.canvasId, name) end)
  if found ~= nil and found:IsValid() then return found end
  found = findIn(top, name)
  if found ~= nil then return found end
  local topName = nil
  pcall(function() topName = UiElementBus.Event.GetName(top) end)
  if topName == name then return top end
  return nil
end

local function build(c)
  anchors()
  local top = topOf(c.entityId)
  local window = element(c, top, "HudWindow")
  local imageSource = element(c, top, "PoiBg")
  local maskSource = element(c, top, "Mask")
  local textSource = element(c, top, "PoiName")
  local layoutElement = element(c, top, "CompassLayoutElement")
  local draggableSource = layoutElement and findIn(layoutElement, "HudLayoutElementDraggable")
  local topName = nil
  pcall(function() topName = UiElementBus.Event.GetName(top) end)
  trace("build: compass " .. idText(c.entityId) .. ", canvas " .. idText(c.canvasId)
    .. ", top " .. tostring(topName) .. "; HudWindow " .. idText(window) .. ", PoiBg " .. idText(imageSource)
    .. ", Mask " .. idText(maskSource) .. ", PoiName " .. idText(textSource)
    .. ", CompassLayoutElement " .. idText(layoutElement) .. ", draggable " .. idText(draggableSource))
  if window == nil then
    -- No HudWindow: the compass's own parent holds the minimap.
    window = top
  end
  if imageSource == nil or maskSource == nil then
    problem = "no " .. (imageSource == nil and "PoiBg" or "Mask") .. " in the compass canvas"
    return false
  end

  local made = { tiles = {} }
  made.holder = image(imageSource, window)
  trace("holder " .. idText(made.holder))
  color(made.holder, 0, 0, 0, 0)
  -- The frame: stretched to the holder with fixed pixel margins, so its widths never change
  -- with the minimap's size.
  made.glows, made.frame = {}, {}
  for _, layer in ipairs(GLOWS) do
    local id = image(imageSource, made.holder)
    place(id, STRETCH, -layer.out, -layer.out, layer.out, layer.out)
    color(id, layer.r, layer.g, layer.b, layer.a)
    table.insert(made.glows, id)
  end
  for _, layer in ipairs(FRAME) do
    local id = image(imageSource, made.holder)
    place(id, STRETCH, -layer.out, -layer.out, layer.out, layer.out)
    color(id, layer.r, layer.g, layer.b, layer.a)
    table.insert(made.frame, id)
  end

  made.mask = clone(maskSource, made.holder)
  -- The compass's own strip inside the mask copy goes.
  local strip = findIn(made.mask, "Directions")
  if strip ~= nil then
    local gone = pcall(function() UiElementBus.Event.DestroyElement(strip) end)
    if not gone then enable(strip, false) end
  end
  place(made.mask, STRETCH, 0, 0, 0, 0)
  pcall(function() UiImageBus.Event.SetImageType(made.mask, eUiImageType_Stretched) end)
  enable(made.mask, true)

  made.background = image(imageSource, made.mask)
  place(made.background, STRETCH, 0, 0, 0, 0)
  color(made.background, 0.12, 0.11, 0.09, 1)
  made.rotor = image(imageSource, made.mask)
  place(made.rotor, CENTER, 0, 0, 0, 0)
  color(made.rotor, 0, 0, 0, 0)
  for at = 1, POOL do
    local id = image(imageSource, made.rotor)
    enable(id, false)
    made.tiles[at] = { id = id, key = nil, exists = false }
  end
  -- Route lines, between the tiles and the icons; each turns about its centre.
  made.routes = {}
  for at = 1, ROUTE_POOL do
    local id = image(imageSource, made.rotor)
    pcall(function() UiTransformBus.Event.SetPivot(id, Vector2(0.5, 0.5)) end)
    enable(id, false)
    made.routes[at] = id
  end
  made.icons = {}
  for at = 1, ICON_POOL do
    local id = image(imageSource, made.rotor)
    enable(id, false)
    made.icons[at] = { id = id, sprite = nil }
  end

  made.arrow = image(imageSource, made.holder, PLAYER_SPRITE)
  place(made.arrow, CENTER, -ARROW_SIZE / 2, -ARROW_SIZE / 2, ARROW_SIZE / 2, ARROW_SIZE / 2)

  if textSource ~= nil then
    made.north = clone(textSource, made.holder)
    pcall(function() UiTextBus.Event.SetText(made.north, "N") end)
    enable(made.north, true)
  end

  -- The HUD editor's handle: a copy of the compass's, named for us.
  if draggableSource ~= nil then
    local ok = pcall(function()
      made.draggable = clone(draggableSource, made.holder)
      place(made.draggable, STRETCH, 0, 0, 0, 0)
      for _, name in ipairs({ "Frame", "Fill" }) do
        local part = findIn(made.draggable, name)
        if part ~= nil then place(part, STRETCH, 0, 0, 0, 0) end
      end
      local handle = c.registrar:GetEntityTable(made.draggable)
      handle:SetElementName(LAYOUT_NAME)
      local label = findIn(made.draggable, "NameText")
      if label ~= nil then UiTextBus.Event.SetText(label, "Minimap") end
    end)
    if not ok then made.draggable = nil end
  end
  trace("built: draggable " .. idText(made.draggable) .. ", north " .. idText(made.north))
  ui = made
  return true
end

local function compassReady(c)
  if compass == c and ui ~= nil then
    draw()
    return
  end
  if compass == c then return end    -- built and failed for this compass: no second try
  compass = c
  ui = nil
  problem = nil
  settings = load()
  trace("CompassReady: settings " .. encode(settings))
  local ok, err = pcall(build, c)
  if not ok or ui == nil then
    ui = nil
    trace("build failed: " .. tostring(problem or err))
    Channel.Notify("Minimap failed: " .. tostring(problem or err or "unknown"))
    return
  end
  applyShape()
  pcall(function()
    c.dataLayer:RegisterAndExecuteDataCallback(Minimap, LAYOUT_PATH, function()
      local t = nil
      pcall(function() t = c.dataLayer:GetDataNodeValueTable(LAYOUT_PATH) end)
      layout = t
      applyLayout()
    end)
  end)
  applyLayout()
  pcall(function()
    c.dataLayer:RegisterDataObserver(Minimap, "Hud.LocalPlayer.Position", function(_, value)
      if value ~= nil then
        position = value
        draw()
      end
    end)
  end)
  pcall(function()
    c.dataLayer:RegisterDataObserver(Minimap, "Hud.LocalPlayer.PlayerHeading", function(_, value)
      if type(value) == "number" then
        heading = value
        draw()   -- the arrow (north up) or the map (rotating) turns
      end
    end)
  end)
  pcall(function() position = c.dataLayer:GetDataFromNode("Hud.LocalPlayer.Position") end)
  pcall(function() Channel.Watch(c, Minimap, PREFIX .. " ", onLine) end)
  pcall(connectBosses)
  draw()
  -- While the minimap is new: says it was built (and whether it is hidden), so a missing map
  -- tells a failed build, a hidden map and a hook that never ran apart.
  local where = ""
  if not settings.show then where = " (hidden in settings)"
  elseif not shown() then where = " (hidden in this game mode)" end
  Channel.Notify("Minimap ready" .. where)
  trace("ready" .. where)
  trace("up from holder: " .. describeUp(ui.holder))
  trace("up from a tile: " .. describeUp(ui.tiles[1].id))
  trace("up from the compass: " .. describeUp(c.entityId))
  for _, seconds in ipairs({ 5, 30 }) do
    Channel.Later({}, seconds, function()
      if ui ~= nil then trace("after " .. seconds .. " s: " .. where(ui.holder)) end
    end)
  end
end

function Minimap.CompassReady(c)
  local ok, err = pcall(compassReady, c)
  if not ok then
    ui = nil
    trace("CompassReady failed: " .. tostring(err))
    Channel.Notify("Minimap failed: " .. tostring(err))
  end
end

---------------------------------------------------------------------------------------------
-- The options page (the options canvas's copy).

local options = nil
local posted = 0

local function set(key, value)
  value = parse(key, value)
  if value == nil then return end
  settings[key] = value
  pcall(function() LyShineDataLayerBus.Broadcast.SetData(NODE .. NODES[key], value) end)
  save(settings)
  posted = posted + 1
  if options ~= nil then
    Channel.Post(options, PREFIX .. " " .. posted .. " set " .. key .. " " .. tostring(value))
  end
end

local function sliderValue(slider)
  local value = nil
  pcall(function() value = UiSliderBus.Event.GetValue(slider.entityId) end)
  return value
end

-- Whether the rows' data nodes can be made: the game's rows read their value from one.
local function makeNodes(o)
  for _, key in ipairs(KEYS) do
    local path = NODE .. NODES[key]
    pcall(function() LyShineDataLayerBus.Broadcast.SetData(path, settings[key]) end)
    local value, node = nil, nil
    pcall(function() value = o.dataLayer:GetDataFromNode(path) end)
    pcall(function() node = o.dataLayer:GetDataNode(path) end)
    if value == nil or node == nil then return false end
  end
  return true
end

local CYCLES = { size = { 160, 220, 280, 340, 400 }, range = { 100, 200, 300, 450, 600 } }

local function nextIn(list, current)
  for at, value in ipairs(list) do
    if value > current then return value end
  end
  return list[1]
end

local function describe()
  return string.format("Minimap: %s, %s, %s, %d px, %d m",
    settings.show and "shown" or "hidden",
    settings.square and "square" or "circle",
    settings.rotate and "rotating" or "north up",
    settings.size, settings.range)
end

local function installCallbacks(o)
  o.ProjectNPMinimapShow = function() set("show", true) end
  o.ProjectNPMinimapHide = function() set("show", false) end
  o.ProjectNPMinimapCircle = function() set("square", false) end
  o.ProjectNPMinimapSquare = function() set("square", true) end
  o.ProjectNPMinimapNorthUp = function() set("rotate", false) end
  o.ProjectNPMinimapRotate = function() set("rotate", true) end
  o.ProjectNPMinimapSize = function(_, slider)
    local value = sliderValue(slider)
    if value ~= nil then set("size", value) end
  end
  o.ProjectNPMinimapRange = function(_, slider)
    local value = sliderValue(slider)
    if value ~= nil then set("range", value) end
  end
  -- Buttons, should the data nodes not be there.
  o.ProjectNPMinimapCycleShow = function()
    set("show", not settings.show)
    Channel.Notify(describe())
  end
  o.ProjectNPMinimapCycleShape = function()
    set("square", not settings.square)
    Channel.Notify(describe())
  end
  o.ProjectNPMinimapCycleRotate = function()
    set("rotate", not settings.rotate)
    Channel.Notify(describe())
  end
  o.ProjectNPMinimapCycleSize = function()
    set("size", nextIn(CYCLES.size, settings.size))
    Channel.Notify(describe())
  end
  o.ProjectNPMinimapCycleRange = function()
    set("range", nextIn(CYCLES.range, settings.range))
    Channel.Notify(describe())
  end
end

local function rows(o, withNodes)
  local toggle, slider, button = o.INPUT_TYPE_TOGGLE, o.INPUT_TYPE_SLIDER, o.INPUT_TYPE_BUTTON
  if withNodes then
    return {
      { subheader = "Minimap" },
      { text = "Show minimap", desc = "Shows the minimap on the HUD (outside dungeons and arenas).",
        dataNode = "ProjectNP.Minimap.Show", inputType = toggle,
        callback1 = "ProjectNPMinimapHide", callback2 = "ProjectNPMinimapShow",
        inputText1 = "@ui_off", inputText2 = "@ui_on" },
      { text = "Minimap shape", desc = "A round or a square minimap.",
        dataNode = "ProjectNP.Minimap.Square", inputType = toggle,
        callback1 = "ProjectNPMinimapCircle", callback2 = "ProjectNPMinimapSquare",
        inputText1 = "Circle", inputText2 = "Square" },
      { text = "Minimap rotation", desc = "North always up, or the map turning with the camera.",
        dataNode = "ProjectNP.Minimap.Rotate", inputType = toggle,
        callback1 = "ProjectNPMinimapNorthUp", callback2 = "ProjectNPMinimapRotate",
        inputText1 = "North up", inputText2 = "Rotate" },
      { text = "Minimap size", desc = "The minimap's width and height, in pixels. Move it in the HUD editor.",
        dataNode = "ProjectNP.Minimap.Size", inputType = slider, callback = "ProjectNPMinimapSize",
        minValue = LIMITS.size[1], maxValue = LIMITS.size[2] },
      { text = "Minimap range", desc = "How far the minimap shows, in metres from the player to its edge.",
        dataNode = "ProjectNP.Minimap.Range", inputType = slider, callback = "ProjectNPMinimapRange",
        minValue = LIMITS.range[1], maxValue = LIMITS.range[2] },
    }
  end
  local function row(text, desc, callback)
    return { text = text, desc = desc, inputType = button, callback = callback, inputText = "Change" }
  end
  return {
    { subheader = "Minimap" },
    row("Show minimap", "Shows or hides the minimap.", "ProjectNPMinimapCycleShow"),
    row("Minimap shape", "Circle or square.", "ProjectNPMinimapCycleShape"),
    row("Minimap rotation", "North up, or turning with the camera.", "ProjectNPMinimapCycleRotate"),
    row("Minimap size", "160 to 400 pixels.", "ProjectNPMinimapCycleSize"),
    row("Minimap range", "100 to 600 metres.", "ProjectNPMinimapCycleRange"),
  }
end

-- Where the section goes: after the game's map row, else before the HUD section, else last.
local function insertAt(list)
  for at, row in ipairs(list) do
    if type(row) == "table" and row.dataNode == "Controls.AutoZoomMapInSettlement" then
      return at + 1
    end
  end
  for at, row in ipairs(list) do
    if type(row) == "table" and row.subheader == "@ui_section_hud" then return at end
  end
  return #list + 1
end

local function optionsSpawnList(o, list)
  if list == nil or list ~= o.GameplayListItemData or list.projectnpMinimap then return end
  list.projectnpMinimap = true
  options = o
  settings = load()
  installCallbacks(o)
  local added = rows(o, makeNodes(o))
  local at = insertAt(list)
  for offset, row in ipairs(added) do
    table.insert(list, at + offset - 1, row)
  end
end

function Minimap.OptionsSpawnList(o, list, content)
  pcall(optionsSpawnList, o, list, content)
end

return Minimap
