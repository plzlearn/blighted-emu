-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Project Undying: named map markers on the world map.
-- Module at a NEW path, lyshineui/undying/mapmarkers.luac (the launcher registers it in the
-- optimized asset catalog). This mod's part (made by make_markers_toml.py) hooks two functions
-- of lyshineui/worldmap/magicmap.luac:
--   MagicMap:SetIsVisible(isVisible) calls SetVisible(map, isVisible) first;
--   MagicMap:MapRightClick() calls RightClick(map) first, and skips the game's waypoint code
--   when it returns true.
--
-- On the map:
--   * Each saved marker is a map icon (a copy of the markers layer's IconPrototype, as the game
--     makes its own icons) in the marker's icon and colour. Its name label shows only while the
--     cursor is on it, so a zoomed-out map stays readable.
--   * A "Custom Markers" checkbox at the end of the map's Filters pane (under its own
--     CUSTOM MARKERS header) shows or hides all of them. Without the pane, a button at the
--     bottom centre does.
--   * A right-click on the map opens a small menu at the cursor: "Ping" (the game's own
--     right-click: the waypoint there) and "Add Custom Marker" (the marker popup for that spot).
--     On one of our markers the second is "Edit Marker" (the popup for it: name, colour, icon,
--     Save, Set Waypoint and Delete). A right-click on the waypoint itself still removes it, and
--     a spectator's right-click is the game's.
-- The module talks to the sim with hidden lines, as the mastery presets do: it sends
-- "!marker ..." through the chat system (the sim takes them and never shows them) and the sim
-- answers on the group alert channel (Chat.GroupAlertMessage), which the chat window never
-- shows; the module reads the answer and puts the value back as it was.
--
-- On the compass (lyshineui/compass/compass.luac: CacheAnimations, which its OnInit calls once,
-- calls CompassReady(compass) first), each shown marker is a point of interest within
-- COMPASS_RANGE metres, in its icon and colour, with the compass's own distance. The list is
-- asked for when the compass starts, so the compass has the markers without opening the map.
--
-- Two copies: the map's script and the compass's each load the module in their own Lua
-- environment, and nothing set in one (a global, even a field of the `string` table) is seen
-- by the other: in game the compass's copy had the markers while the map's said they were
-- still loading. So the copies work side by side, each with its own markers, both reading the
-- sim's answers:
--   * the copy that first sees an answer must not hide it from the other: an answer seen
--     through the compass puts the group alert back a moment later, one seen through the map
--     at once (the map's watcher is the later one, as the map opens after the compass starts);
--   * the show/hide choice, made on the map, goes to the compass's copy as a line of ours on
--     the same channel ("show").
local Markers = {}

local ANSWER_PATH = "Chat.GroupAlertMessage"
local ANSWER_PREFIX = "[Marker]"
local OTHER_PREFIX = "[Preset]"     -- the mastery presets' answers: never kept as the alert
local CHAT_CANVAS = "LyShineUI/HUD/Chat/Chat.uicanvas"
local POPUP_CANVAS = "LyShineUI/Popup/Popup.uicanvas"
local ICON_TYPE = "PersonalPin"     -- MapTypes.iconTypes.PersonalPin
local NAME_MAX = 24                 -- as the sim (map_markers::marker_name)
local MAX_MARKERS = 50
local WAIT_SECONDS = 5
local PAGE_DELAY = 0.4              -- between list requests: the client throttles rapid sends
local CLICK_RADIUS = 28             -- viewport pixels: a right-click this near a marker edits it
-- Metres: a marker further away is not on the compass (the range of its own points of interest).
local COMPASS_RANGE = 100
local LIST_RETRY = 8                -- seconds without an answer before a list page is asked again
local LIST_TRIES = 6
local COMPASS_START_DELAY = 5       -- seconds after the compass starts before the list is asked
local NAME_POLL = 0.2               -- seconds between name checks while the popup is open
local HOVER_POLL = 0.1              -- seconds between hover checks while the map is open
local MENU_W = 300                  -- the right-click menu
local MENU_ROW = 54
local MENU_H = 12 + 2 * MENU_ROW + 6
local NAME_GOOD_ICON = "lyshineui/images/charactercreation/validationicongood.dds"
local CROSS_ICON = "lyshineui/images/charactercreation/validationiconbad.dds"
-- Buttons of the map's own canvas to copy (a copy of a button of another canvas does not
-- press): the first one found.
local BUTTON_SOURCES = { "RedeemTokensButton", "CenterPlayer", "MapButton" }

-- Indexes 0.. as the sim stores them.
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

-- The popup's size and rows (offsets from its centre, y down).
local POPUP_W = 760
local POPUP_H = 560
local SWATCH = 48
local SWATCH_GAP = 12
local ICON_GAP = 8

local map = nil              -- the MagicMap element table
local root = nil             -- the map canvas's top element: our button and popup go there
local menu = nil             -- { parts, frame, ping, add }: the right-click menu
local menuAt = nil           -- { position, marker }: what the open menu is for
local popup = nil            -- { parts, field, mark, title, save, waypoint, delete, swatches, icons }
local markers = {}           -- id -> { id, x, y, color, icon, name }
local icons = {}             -- id -> icon entity id on the map
local iconTables = {}        -- id -> the icon's script table (positionalicon.luac)
local shown = true           -- the Custom Markers button: icons shown
local hovered = nil          -- the marker id whose label shows
local toggle = nil           -- the Custom Markers button (only when the Filters pane is missing)
local filterRow = nil        -- { header, row, checkbox, list }: our rows in the Filters pane
local loaded = false         -- the whole list arrived
local listing = nil          -- { page }: the list page asked for, while the list loads
local listToken = 0
local compass = nil          -- the CompassScreen table (compass.luac), once it started
local onCompass = {}         -- marker id -> true: on the compass
local editing = nil          -- { id = nil for a new one, x, y, color, icon }
local waiting = false
local waitedAt = 0
local lastAlert = ""
local observed = setmetatable({}, { __mode = "k" })  -- elements whose data layer we watch
local lastSerial = nil       -- the serial of the last answer handled
local broken = false
local built = false
local waitToken = 0
-- The game's timer (the map's own click delay uses it): a module's own tick never ran (the
-- mastery presets' README). Each purpose has its own owner, as a new delay of an owner may
-- replace its last.
local timing = nil
local pageOwner = {}
local waitOwner = {}
local nameOwner = {}
local hoverOwner = {}
local hoverTimer = 0

local CENTER = nil
local STRETCH = nil

local function now()
  local ok, t = pcall(function() return os.clock() end)
  if ok and t then return t end
  return 0
end

-- Runs `fn` after `seconds` through the game's timer; at once without one.
local function later(owner, seconds, fn)
  if timing == nil then
    pcall(function() timing = RequireScript("LyShineUI._Common.TimingUtils") end)
  end
  local ok = timing ~= nil and pcall(function() timing:Delay(seconds, owner, function() pcall(fn) end) end)
  if not ok then pcall(fn) end
end

local function send(line)
  pcall(function()
    ChatComponentBus.Broadcast.SendChatMessage(eChatMessageType_Global, line, "", vector_ItemDescriptor())
  end)
end

local function notify(text)
  if text == nil or text == "" then return end
  pcall(function()
    local data = NotificationData()
    data.type = "Minor"
    data.text = text
    UiNotificationsBus.Broadcast.EnqueueNotification(data)
  end)
end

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

local function count()
  local n = 0
  for _ in pairs(markers) do n = n + 1 end
  return n
end

local function colorOf(index)
  local c = COLORS[(index or 0) + 1] or COLORS[1]
  return Color(c.r, c.g, c.b)
end

local function iconOf(index)
  local i = ICONS[(index or 0) + 1] or ICONS[1]
  return i.path
end

-- Whether `name` is a name the sim takes: spaces trimmed and runs of them made one, 1 to
-- NAME_MAX characters of letters, digits, spaces and -_'.!?#&()+:
local function tidyName(name)
  name = string.gsub(string.gsub(name or "", "^%s+", ""), "%s+$", "")
  return (string.gsub(name, "%s+", " "))
end

-- Why the sim would refuse `name`, or nil when it takes it.
local function nameProblem(name)
  name = tidyName(name)
  local length = string.len(name)
  if length == 0 then return "Give the marker a name." end
  if length > NAME_MAX then return "A name has at most " .. NAME_MAX .. " characters." end
  if string.find(name, "^[%w '%.!_%-%?#&%(%)%+:]+$") == nil then
    return "Use letters, digits, spaces and - _ ' . ! ? # & ( ) + : only."
  end
  return nil
end

local function validName(name)
  return nameProblem(name) == nil
end

-- "<id>,<x>,<y>,<color>,<icon>,<name>"
local function readMarker(field)
  local id, x, y, color, icon, name = string.match(field or "", "^(%d+),(%-?%d+),(%-?%d+),(%d+),(%d+),(.*)$")
  if id == nil then return nil end
  return { id = tonumber(id), x = tonumber(x), y = tonumber(y), color = tonumber(color),
    icon = tonumber(icon), name = name }
end

---------------------------------------------------------------------------------------------
-- The icons on the map.

local function layer()
  return map and map.MarkersLayer
end

-- The icon's name label on or off. The icon's own zoom handler (OnZoomLevelChanged) turns
-- LabelParent on again from isLabelValid, so both change.
local function setLabel(id, on)
  local icon = iconTables[id]
  if icon == nil then return end
  pcall(function()
    icon.isLabelValid = on
    UiElementBus.Event.SetIsEnabled(icon.Properties.LabelParent, on)
  end)
end

local function removeIcon(id)
  local icon = icons[id]
  icons[id] = nil
  iconTables[id] = nil
  if hovered == id then hovered = nil end
  if icon ~= nil then pcall(function() UiElementBus.Event.DestroyElement(icon) end) end
end

local function removeAllIcons()
  for id in pairs(icons) do removeIcon(id) end
end

-- One marker as a map icon: a copy of the layer's icon prototype, given its data as the
-- layer's own UpdateRegionLabels gives a region's (positionalicon.luac SetData).
local function drawIcon(marker)
  removeIcon(marker.id)
  local l = layer()
  if l == nil then return end
  local position = Vector3(marker.x, marker.y, 0)
  local inBounds = true
  pcall(function() inBounds = map:IsWorldPositionInBounds(position) end)
  if inBounds == false then return end
  local clone = UiCanvasBus.Event.CloneElement(l.canvasId, l.Properties.IconPrototype, l.entityId, EntityId())
  if clone == nil or not clone:IsValid() then return end
  icons[marker.id] = clone
  local icon = l.registrar:GetEntityTable(clone)
  if icon == nil then return end
  local iconType = ICON_TYPE
  pcall(function() iconType = l.iconTypes[ICON_TYPE] or ICON_TYPE end)
  local data = {
    index = "undying-marker-" .. marker.id,
    iconType = iconType,
    dataManagerId = l.entityId,
    parentEntity = l.entityId,
    sourceType = l.sourceType,
    anchors = l:WorldPositionToAnchors(position),
    imageFGColor = colorOf(marker.color),
    imageFGPath = iconOf(marker.icon),
    scalesWithZoom = true,
    scale = 1,
    minScale = 1,
    maxScale = 1.5,
    label = marker.name,
    titleText = marker.name,
    descriptionText = "Your marker. Right-click to change it.",
  }
  pcall(function() icon:SetData(data) end)
  iconTables[marker.id] = icon
  setLabel(marker.id, false)
  pcall(function() UiElementBus.Event.SetIsEnabled(clone, shown) end)
  -- Clicks go through to the map, so a right-click on the marker reaches MapRightClick.
  pcall(function()
    local area = icon.Properties.InteractArea
    if area ~= nil and area:IsValid() then UiInteractableBus.Event.SetIsHandlingEvents(area, false) end
  end)
end

local function drawAll()
  removeAllIcons()
  for _, marker in pairs(markers) do pcall(drawIcon, marker) end
end

---------------------------------------------------------------------------------------------
-- The compass: each shown marker as a point of interest (CompassScreen:AddMarkerDataForDisplay,
-- as the compass adds capitals). An entry without keyId skips the compass's territory checks;
-- its discoveryRadiusSq is its range.

local function compassUuid(id)
  return "undying-marker-" .. id
end

local function compassRemove(id)
  if compass == nil or not onCompass[id] then return end
  onCompass[id] = nil
  pcall(function()
    compass:RemoveMarkerDataForDisplay(compass.iconTypes.PointOfInterest, compassUuid(id))
  end)
end

local function compassAdd(marker)
  if compass == nil then return end
  compassRemove(marker.id)
  if not shown then return end
  local z = 0
  pcall(function()
    z = MapComponentBus.Broadcast.GetTerritoryZPosFromWorldPos(Vector3(marker.x, marker.y, 0)) or 0
  end)
  local added = pcall(function()
    compass:AddMarkerDataForDisplay({
      position = Vector3(marker.x, marker.y, z),
      iconType = compass.iconTypes.PointOfInterest,
      imageFGPath = iconOf(marker.icon),
      imageFGColor = colorOf(marker.color),
      markerUuid = compassUuid(marker.id),
      discoveryRadiusSq = COMPASS_RANGE * COMPASS_RANGE,
    })
  end)
  if added then onCompass[marker.id] = true end
end

local function compassSyncAll()
  if compass == nil then return end
  for id in pairs(onCompass) do compassRemove(id) end
  if not shown then return end
  for _, marker in pairs(markers) do compassAdd(marker) end
end

---------------------------------------------------------------------------------------------
-- Buttons and the popup.

local function findButtonSource()
  for _, name in ipairs(BUTTON_SOURCES) do
    local id = UiCanvasBus.Event.FindElementByName(map.canvasId, name)
    if id ~= nil and id:IsValid() then return id end
  end
  return nil
end

local buttonSource = nil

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
  pcall(function() button:SetCallback(callback, Markers) end)
  return button
end

-- An invisible button over `id`-sized place: takes the click for an image that does not press.
local function overlay(parent, anchors, left, top, width, height, tooltip, callback)
  local over = cloneButton(parent, anchors, left, top, width, height, "", callback)
  if over == nil then return nil end
  pcall(function() UiFaderBus.Event.SetFadeValue(over.entityId, 0) end)
  if tooltip ~= nil then pcall(function() over:SetTooltip(tooltip) end) end
  return over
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

-- A plain image under `parent` (a copy of the popup's close icon, given `path`).
local function image(parent, anchors, left, top, right, bottom, path)
  local id = cloneFrom(POPUP_CANVAS, "CloseButtonIcon", parent)
  if id == nil then return nil end
  place(id, anchors, left, top, right, bottom)
  pcall(function() UiImageBus.Event.SetSpritePathname(id, path) end)
  return id
end

local function refreshPopup()
  if popup == nil or editing == nil then return end
  for index, swatch in ipairs(popup.swatches) do
    pcall(function()
      UiImageBus.Event.SetColor(swatch, colorOf(index - 1))
      UiImageBus.Event.SetAlpha(swatch, (editing.color == index - 1) and 1 or 0.35)
    end)
  end
  for index, icon in ipairs(popup.icons) do
    pcall(function()
      UiImageBus.Event.SetColor(icon, colorOf(editing.color))
      UiImageBus.Event.SetAlpha(icon, (editing.icon == index - 1) and 1 or 0.35)
    end)
  end
  local isNew = editing.id == nil
  pcall(function()
    UiTextBus.Event.SetText(popup.title, isNew and "NEW MARKER" or "EDIT MARKER")
  end)
  enable(popup.delete and popup.delete.entityId, not isNew)
  enable(popup.waypoint and popup.waypoint.entityId, not isNew)
  pcall(function()
    -- A new marker's Save sits in the middle; an old one's at the left of the three.
    local left = isNew and -90 or -290
    place(popup.save.entityId, CENTER, left, POPUP_H / 2 - 90, left + 180, POPUP_H / 2 - 40)
  end)
end

local function fieldText()
  local name = ""
  pcall(function() name = UiTextInputBus.Event.GetText(popup.field) or "" end)
  return name
end

-- Shows whether the typed name is one the sim takes: the mark, the reason under the box, and
-- Save. Runs on the box's change events and on a timer while the popup is open (the events
-- alone did not reach us in game).
local lastChecked = nil
local function checkName(typed)
  if popup == nil or editing == nil then return end
  local name = typed
  if type(name) ~= "string" then name = fieldText() end
  if name == lastChecked then return end
  lastChecked = name
  local problem = nameProblem(name)
  local ok = problem == nil
  if popup.mark ~= nil then
    pcall(function() UiImageBus.Event.SetSpritePathname(popup.mark, ok and NAME_GOOD_ICON or CROSS_ICON) end)
  end
  if popup.hint ~= nil then
    -- An empty box is not an error yet: say what to do only once something is typed.
    local text = problem or ""
    if name == "" then text = "" end
    pcall(function() UiTextBus.Event.SetText(popup.hint, text) end)
  end
  pcall(function() popup.save:SetEnabled(ok and not waiting) end)
end

local nameTimer = 0
local function pollName(token)
  if editing == nil or token ~= nameTimer then return end
  checkName()
  later(nameOwner, NAME_POLL, function() pollName(token) end)
end

local function showPopup(visible)
  if popup == nil then return end
  for _, id in ipairs(popup.parts) do enable(id, visible) end
  pcall(function() SetActionmapsForTextInput(map.canvasId, visible) end)
  if visible then
    refreshPopup()
    pcall(function()
      local marker = editing.id and markers[editing.id]
      UiTextInputBus.Event.SetText(popup.field, marker and marker.name or "")
      UiCanvasBus.Event.SetActiveInteractable(map.canvasId, popup.field, true)
      UiTextInputBus.Event.BeginEdit(popup.field)
    end)
    lastChecked = nil
    checkName()
    nameTimer = nameTimer + 1
    local token = nameTimer
    later(nameOwner, NAME_POLL, function() pollName(token) end)
  end
end

local function closePopup()
  if editing == nil then return end
  editing = nil
  showPopup(false)
end

local function startWait(line)
  waiting = true
  waitedAt = now()
  waitToken = waitToken + 1
  local token = waitToken
  send(line)
  -- No answer in WAIT_SECONDS: buttons work again.
  later(waitOwner, WAIT_SECONDS, function()
    if waiting and waitToken == token then waiting = false end
  end)
end

local function onSave()
  if editing == nil or waiting then return end
  local name = fieldText()
  local problem = nameProblem(name)
  if problem ~= nil then
    lastChecked = nil
    checkName(name)
    notify(problem)
    return
  end
  name = tidyName(name)
  local e = editing
  closePopup()
  if e.id == nil then
    startWait("!marker add " .. e.x .. " " .. e.y .. " " .. e.color .. " " .. e.icon .. " " .. name)
  else
    startWait("!marker edit " .. e.id .. " " .. e.color .. " " .. e.icon .. " " .. name)
  end
end

local function onDelete()
  if editing == nil or editing.id == nil or waiting then return end
  local id = editing.id
  closePopup()
  startWait("!marker del " .. id)
end

local function onWaypoint()
  if editing == nil or editing.id == nil then return end
  local marker = markers[editing.id]
  closePopup()
  if marker == nil then return end
  pcall(function() WaypointsRequestBus.Broadcast.RequestSetWaypoint(Vector3(marker.x, marker.y, 0)) end)
end

local function pickColor(index)
  if editing == nil then return end
  editing.color = index
  refreshPopup()
end

local function pickIcon(index)
  if editing == nil then return end
  editing.icon = index
  refreshPopup()
end

local function buildPopup()
  local made = { parts = {}, swatches = {}, icons = {} }
  local function keep(id)
    if id ~= nil then table.insert(made.parts, id) end
    return id
  end
  -- An invisible full-screen button takes the clicks behind the popup; the scrim darkens.
  local blocker = overlay(root, STRETCH, -2000, -2000, 4000, 4000, nil, function() end)
  if blocker ~= nil then
    place(blocker.entityId, STRETCH, -2000, -2000, 2000, 2000)
    keep(blocker.entityId)
  end
  local scrim = keep(cloneFrom(POPUP_CANVAS, "PopupScrim", root))
  if scrim ~= nil then place(scrim, STRETCH, -2000, -2000, 2000, 2000) end
  local frame = cloneFrom(POPUP_CANVAS, "FrameMultiBg", root)
  if frame == nil then return nil end
  keep(frame)
  place(frame, CENTER, -POPUP_W / 2, -POPUP_H / 2, POPUP_W / 2, POPUP_H / 2)
  local top = -POPUP_H / 2
  local title = cloneFrom(POPUP_CANVAS, "Title", frame)
  if title ~= nil then
    place(title, CENTER, -POPUP_W / 2 + 40, top + 30, POPUP_W / 2 - 40, top + 80)
    pcall(function() UiTextBus.Event.SetHorizontalTextAlignment(title, eUiHAlign_Center) end)
    made.title = title
  end
  local divider = cloneFrom(POPUP_CANVAS, "Divider", frame)
  if divider ~= nil then place(divider, CENTER, -POPUP_W / 2 + 30, top + 92, POPUP_W / 2 - 30, top + 98) end
  local close = cloneFrom(POPUP_CANVAS, "ButtonClose", frame)
  if close ~= nil then
    place(close, CENTER, POPUP_W / 2 - 40, top - 20, POPUP_W / 2 + 24, top + 44)
    -- The X presses only through its own canvas's script: ours over it closes the popup.
    local over = overlay(frame, CENTER, POPUP_W / 2 - 40, top - 20, 64, 64, nil, closePopup)
    if over ~= nil then
      -- The hover reaches ours, not the X: hand it on, so the X's gold highlight fades in as on
      -- the game's popups (its own OnHover, or the fade of its focus image), as the mastery
      -- presets' rename popup does.
      local focusImage = nil
      pcall(function() focusImage = UiElementBus.Event.FindChildByName(close, "CloseButtonIconFocus") end)
      local function hover(on)
        local done = pcall(function()
          local x = map.registrar:GetEntityTable(close)
          if on then x:OnHover() else x:OnUnhover() end
        end)
        if not done and focusImage ~= nil then
          pcall(function()
            map.ScriptedEntityTweener:Play(focusImage, 0.15, { opacity = on and 1 or 0, ease = "QuadOut" })
          end)
        end
      end
      pcall(function() over:SetFocusCallback(function() hover(true) end, Markers) end)
      pcall(function() over:SetUnfocusCallback(function() hover(false) end, Markers) end)
    end
  end
  -- The name box: a copy of the chat window's whisper box.
  local field = cloneFrom(CHAT_CANVAS, "WhisperTextField", frame)
  if field == nil then return nil end
  place(field, CENTER, -290, top + 130, 290, top + 182)
  for _, name in ipairs({ "AnimationSpinner", "WhisperTextTip" }) do
    pcall(function()
      local child = UiElementBus.Event.FindChildByName(field, name)
      if child ~= nil and child:IsValid() then UiElementBus.Event.SetIsEnabled(child, false) end
    end)
  end
  pcall(function()
    local hint = UiElementBus.Event.FindChildByName(field, "WhisperPlaceholderText")
    if hint ~= nil and hint:IsValid() then
      UiTextBus.Event.SetText(hint, "")
      UiElementBus.Event.SetIsEnabled(hint, false)
    end
  end)
  pcall(function() UiTextInputBus.Event.SetMaxStringLength(field, NAME_MAX + 1) end)
  pcall(function()
    local mark = cloneFrom(POPUP_CANVAS, "CloseButtonIcon", field)
    if mark ~= nil then
      place(mark, UiAnchors(1, 0.5, 1, 0.5), -36, -12, -12, 12)
      made.mark = mark
    end
  end)
  pcall(function()
    made.enter = UiTextInputNotificationBus.Connect({
      OnTextInputEnter = function() pcall(onSave) end,
      OnTextInputChange = function(a, b)
        local text = type(b) == "string" and b or (type(a) == "string" and a or nil)
        pcall(checkName, text)
      end,
      OnTextInputEndEdit = function() pcall(checkName) end,
    }, field)
  end)
  made.field = field
  -- Why the name is refused, under the box: a copy of the popup's description text.
  local hint = cloneFrom(POPUP_CANVAS, "Description", frame)
  if hint ~= nil then
    place(hint, CENTER, -290, top + 186, 290, top + 216)
    pcall(function() UiTextBus.Event.SetFontSize(hint, 22) end)
    pcall(function() UiTextBus.Event.SetColor(hint, Color(1.0, 0.45, 0.4)) end)
    pcall(function() UiTextBus.Event.SetHorizontalTextAlignment(hint, eUiHAlign_Center) end)
    pcall(function() UiTextBus.Event.SetText(hint, "") end)
    made.hint = hint
  end
  -- The colours: the pin, tinted, each with an invisible button over it.
  local colorsWidth = #COLORS * SWATCH + (#COLORS - 1) * SWATCH_GAP
  for index, color in ipairs(COLORS) do
    local left = -colorsWidth / 2 + (index - 1) * (SWATCH + SWATCH_GAP)
    local swatch = image(frame, CENTER, left, top + 236, left + SWATCH, top + 236 + SWATCH, ICONS[1].path)
    if swatch ~= nil then made.swatches[index] = swatch end
    overlay(frame, CENTER, left, top + 236, SWATCH, SWATCH, color.name, function() pickColor(index - 1) end)
  end
  -- The icons, in the chosen colour.
  local iconsWidth = #ICONS * SWATCH + (#ICONS - 1) * ICON_GAP
  for index, icon in ipairs(ICONS) do
    local left = -iconsWidth / 2 + (index - 1) * (SWATCH + ICON_GAP)
    local id = image(frame, CENTER, left, top + 316, left + SWATCH, top + 316 + SWATCH, icon.path)
    if id ~= nil then made.icons[index] = id end
    overlay(frame, CENTER, left, top + 316, SWATCH, SWATCH, icon.name, function() pickIcon(index - 1) end)
  end
  -- Save, Set Waypoint and Delete.
  local buttonsTop = POPUP_H / 2 - 90
  made.save = cloneButton(frame, CENTER, -290, buttonsTop, 180, 50, "Save", onSave)
  if made.save == nil then return nil end
  pcall(function() made.save:SetButtonStyle(made.save.BUTTON_STYLE_CTA) end)
  made.waypoint = cloneButton(frame, CENTER, -90, buttonsTop, 180, 50, "Set Waypoint", onWaypoint)
  made.delete = cloneButton(frame, CENTER, 110, buttonsTop, 180, 50, "Delete", onDelete)
  made.root = frame
  for _, id in ipairs(made.parts) do enable(id, false) end
  return made
end

---------------------------------------------------------------------------------------------
-- The Custom Markers button.

-- The row's icon as the pane's own rows show theirs: full when on, faded to half when off
-- (filterslistitem.luac UpdateIconOpacity, given the state; isEnabled is what lets it fade in).
local function setFilterIcon()
  if filterRow == nil then return end
  local ok = pcall(function()
    local row = map.registrar:GetEntityTable(filterRow.row)
    row.isEnabled = true
    row:UpdateIconOpacity(shown)
  end)
  if not ok and filterRow.icon ~= nil then
    pcall(function() UiFaderBus.Event.SetFadeValue(filterRow.icon, shown and 1 or 0.5) end)
  end
end

local function setToggleText()
  if filterRow ~= nil and filterRow.checkbox ~= nil then
    pcall(function() filterRow.checkbox:SetState(shown) end)
  end
  setFilterIcon()
  if toggle == nil then return end
  pcall(function()
    if shown then
      toggle:SetText("Custom Markers: Shown (" .. count() .. ")")
    else
      toggle:SetText("Custom Markers: Hidden")
    end
  end)
end

local function setShown(on)
  shown = on
  for _, id in pairs(icons) do enable(id, on) end
  compassSyncAll()
  if not on and hovered ~= nil then
    setLabel(hovered, false)
    hovered = nil
  end
  setToggleText()
end

-- The player's show/hide choice: this copy's, and a "show" line for the other copy (see the
-- top). The line is put back a moment later, so the other copy's watcher sees it.
local showSerial = 2000000000
local function chooseShown(on)
  setShown(on)
  showSerial = showSerial + 1
  pcall(function()
    LyShineDataLayerBus.Broadcast.SetData(ANSWER_PATH,
      ANSWER_PREFIX .. " " .. showSerial .. " show 1 " .. (on and 1 or 0) .. " 0|")
  end)
end

local function onToggle()
  chooseShown(not shown)
end

-- The Filters pane (mapfilterspanel.luac): its rows are copies-to-be of FiltersListItem
-- (filterslistitem.luac: a Checkbox with SetText, SetState and SetCallback(table, fn), and an
-- Icon) in the FiltersList column, under group headers such as InfluenceHeaderContainer. Ours
-- are copies of those, made in the map's own canvas so the checkbox presses, put at the end.
local FILTER_ROW_H = 46
local FILTER_HEADER_H = 60

local function findIn(id, name)
  local found = nil
  pcall(function() found = UiElementBus.Event.FindDescendantByName(id, name) end)
  if found ~= nil and found:IsValid() then return found end
  return nil
end

-- The checkbox's callback ours, and the row's look: the copy's own script may set its own
-- callback when it starts, so this runs again a moment later.
local function claimFilterRow()
  if filterRow == nil then return end
  local id = findIn(filterRow.row, "Checkbox")
  if id == nil then return end
  local checkbox = map.registrar:GetEntityTable(id)
  if checkbox == nil then return end
  filterRow.checkbox = checkbox
  pcall(function()
    checkbox:SetCallback(Markers, function(_, value)
      if type(value) == "boolean" then chooseShown(value) else chooseShown(not shown) end
    end)
  end)
  pcall(function() checkbox:SetText("Custom Markers") end)
  pcall(function() checkbox:SetState(shown) end)
  pcall(function()
    local row = map.registrar:GetEntityTable(filterRow.row)
    row.filterTable = nil
    row:SetIndent(0)
    row:SetIndex(0)
  end)
  setFilterIcon()
end

-- Our header and row last in the list (the pane may move its own rows after we add ours).
local function keepFilterRowsLast()
  if filterRow == nil then return end
  pcall(function()
    UiElementBus.Event.Reparent(filterRow.header, filterRow.list, EntityId())
    UiElementBus.Event.Reparent(filterRow.row, filterRow.list, EntityId())
  end)
end

local function buildFilterRow()
  local list = UiCanvasBus.Event.FindElementByName(map.canvasId, "FiltersList")
  local headerSource = UiCanvasBus.Event.FindElementByName(map.canvasId, "InfluenceHeaderContainer")
  local rowSource = UiCanvasBus.Event.FindElementByName(map.canvasId, "FiltersListItem")
  if list == nil or not list:IsValid() or headerSource == nil or not headerSource:IsValid()
    or rowSource == nil or not rowSource:IsValid() then
    return false
  end
  local header = UiCanvasBus.Event.CloneElement(map.canvasId, headerSource, list, EntityId())
  if header == nil or not header:IsValid() then return false end
  local row = UiCanvasBus.Event.CloneElement(map.canvasId, rowSource, list, EntityId())
  if row == nil or not row:IsValid() then
    pcall(function() UiElementBus.Event.DestroyElement(header) end)
    return false
  end
  filterRow = { header = header, row = row, list = list }
  enable(header, true)
  enable(row, true)
  pcall(function()
    local text = findIn(header, "InfluenceHeaderText")
    if text ~= nil then UiTextBus.Event.SetText(text, "Custom Markers") end
  end)
  pcall(function() UiLayoutCellBus.Event.SetTargetHeight(header, FILTER_HEADER_H) end)
  pcall(function() UiLayoutCellBus.Event.SetTargetHeight(row, FILTER_ROW_H) end)
  pcall(function()
    local icon = findIn(row, "Icon")
    if icon ~= nil then
      UiImageBus.Event.SetSpritePathname(icon, ICONS[1].path)
      UiImageBus.Event.SetAlpha(icon, 1)
      filterRow.icon = icon
    end
  end)
  -- Room for the two in the list, when its height is set rather than fitted.
  pcall(function()
    local offsets = UiTransform2dBus.Event.GetOffsets(list)
    offsets.bottom = offsets.bottom + FILTER_HEADER_H + FILTER_ROW_H
    UiTransform2dBus.Event.SetOffsets(list, offsets)
  end)
  claimFilterRow()
  later({}, 0.3, claimFilterRow)
  return true
end

---------------------------------------------------------------------------------------------
-- The right-click menu.

local function closeMenu()
  menuAt = nil
  if menu == nil then return end
  for _, id in ipairs(menu.parts) do enable(id, false) end
end

-- The game's own right-click: the waypoint at `position` (or off, when it is on the waypoint).
local function onPing()
  local at = menuAt
  closeMenu()
  if at == nil or map == nil then return end
  local position = at.position
  local marker = at.marker and markers[at.marker]
  if marker ~= nil then position = Vector3(marker.x, marker.y, 0) end
  pcall(function() map:SetOrRemoveWaypoint(position) end)
end

local function onAddOrEdit()
  local at = menuAt
  closeMenu()
  if at == nil or popup == nil then return end
  local marker = at.marker and markers[at.marker]
  if marker ~= nil then
    editing = { id = marker.id, x = marker.x, y = marker.y, color = marker.color, icon = marker.icon }
  elseif not loaded then
    notify("Your markers are still loading.")
    return
  elseif count() >= MAX_MARKERS then
    notify("You can keep at most " .. MAX_MARKERS .. " map markers.")
    return
  else
    editing = { x = math.floor(at.position.x + 0.5), y = math.floor(at.position.y + 0.5), color = 0, icon = 0 }
  end
  showPopup(true)
end

local function buildMenu()
  local made = { parts = {} }
  -- An invisible full-screen button behind the menu: a click elsewhere closes it.
  local blocker = overlay(root, STRETCH, 0, 0, 10, 10, nil, closeMenu)
  if blocker ~= nil then
    place(blocker.entityId, STRETCH, -2000, -2000, 2000, 2000)
    table.insert(made.parts, blocker.entityId)
  end
  local frame = cloneFrom(POPUP_CANVAS, "FrameMultiBg", root)
  if frame == nil then return nil end
  table.insert(made.parts, frame)
  local corner = UiAnchors(0, 0, 0, 0)
  place(frame, corner, 0, 0, MENU_W, MENU_H)
  made.frame = frame
  made.ping = cloneButton(frame, corner, 12, 12, MENU_W - 24, MENU_ROW - 6, "Ping", onPing)
  made.add = cloneButton(frame, corner, 12, 12 + MENU_ROW, MENU_W - 24, MENU_ROW - 6, "Add Custom Marker", onAddOrEdit)
  if made.ping == nil or made.add == nil then return nil end
  for _, id in ipairs(made.parts) do enable(id, false) end
  return made
end

-- The menu's top left at the cursor, kept on the screen.
local function placeMenu()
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
    place(menu.frame, CENTER, -MENU_W / 2, -MENU_H / 2, MENU_W / 2, MENU_H / 2)
  else
    place(menu.frame, UiAnchors(0, 0, 0, 0), x, y, x + MENU_W, y + MENU_H)
  end
end

local function openMenu(position, marker)
  if menu == nil then return false end
  menuAt = { position = position, marker = marker }
  pcall(function() menu.add:SetText(marker ~= nil and "Edit Marker" or "Add Custom Marker") end)
  placeMenu()
  for _, id in ipairs(menu.parts) do enable(id, true) end
  return true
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

local function build()
  CENTER = UiAnchors(0.5, 0.5, 0.5, 0.5)
  STRETCH = UiAnchors(0, 0, 1, 1)
  buttonSource = findButtonSource()
  if buttonSource == nil then return false end
  root = topOf(map.entityId)
  -- The Custom Markers checkbox in the Filters pane; a button at the bottom centre without it.
  local rowOk, rowMade = pcall(buildFilterRow)
  if not rowOk or not rowMade then
    filterRow = nil
    toggle = cloneButton(root, UiAnchors(0.5, 1, 0.5, 1), -160, -110, 320, 46, "Custom Markers", onToggle)
    pcall(function() toggle:SetTooltip("Show or hide your custom map markers") end)
  end
  local ok, made = pcall(buildPopup)
  if ok then popup = made end
  local menuOk, menuMade = pcall(buildMenu)
  if not menuOk or menuMade == nil then return false end
  menu = menuMade
  return true
end

---------------------------------------------------------------------------------------------
-- Answers.

-- Asks for list page `page`, and again after LIST_RETRY seconds without an answer (the first
-- ask may come before the sim knows the player).
local function askPage(page, tries)
  listToken = listToken + 1
  local token = listToken
  listing = { page = page }
  send("!marker list " .. page)
  later({}, LIST_RETRY, function()
    if loaded or listToken ~= token then return end
    if (tries or 0) < LIST_TRIES then askPage(page, (tries or 0) + 1) end
  end)
end

-- "[Marker] <serial> <kind> <ok> <a> <b>|<marker>|...|<text>"
local function onAnswer(text)
  local kind, ok, a, b, rest = string.match(text, "^%[Marker%] %d+ (%a+) (%d) (%d+) (%d+)|(.*)$")
  if kind == nil then return end
  local fields = split(rest, "|")
  local said = fields[#fields] or ""
  if kind == "show" then
    -- The other copy's show/hide choice.
    if (a == "1") ~= shown then setShown(a == "1") end
  elseif kind == "list" then
    local page, pages = tonumber(a), tonumber(b)
    if page == 1 then markers = {} end
    for at = 1, #fields - 1 do
      local marker = readMarker(fields[at])
      if marker ~= nil then markers[marker.id] = marker end
    end
    if page < pages then
      local nextPage = page + 1
      listToken = listToken + 1
      listing = { page = nextPage }
      later(pageOwner, PAGE_DELAY, function() askPage(nextPage) end)
    else
      listToken = listToken + 1
      listing = nil
      loaded = true
      drawAll()
      compassSyncAll()
    end
  else
    -- Only the copy that asked says the answer (were there ever two, it is said once).
    local asked = waiting
    waiting = false
    if ok == "1" then
      local id = tonumber(a)
      if kind == "del" then
        markers[id] = nil
        removeIcon(id)
        compassRemove(id)
      else
        local marker = readMarker(fields[1])
        if marker ~= nil then
          markers[marker.id] = marker
          -- A marker just added or changed is one the player wants to see.
          if not shown then setShown(true) end
          pcall(drawIcon, marker)
          compassAdd(marker)
        end
      end
    end
    if asked then notify(said) end
  end
  setToggleText()
end

-- Watches the answers through `element`'s data layer (the map's, and each compass's: a HUD
-- loaded again has a new one). Two watchers may see one answer: its serial lets it count once.
-- `atOnce`: put the group alert back at once (the map's); else a moment later, so a later
-- watcher of the other copy still sees the line (see the top).
local RESTORE_DELAY = 0.1
local function observeAnswers(element, atOnce)
  if element == nil or observed[element] then return end
  observed[element] = true
  pcall(function()
    local current = element.dataLayer:GetDataFromNode(ANSWER_PATH)
    if type(current) == "string" and string.sub(current, 1, 8) ~= ANSWER_PREFIX
      and string.sub(current, 1, 8) ~= OTHER_PREFIX then
      lastAlert = current
    end
  end)
  element.dataLayer:RegisterDataObserver(Markers, ANSWER_PATH, function(_, value)
    if type(value) ~= "string" then return end
    local head = string.sub(value, 1, 8)
    if head ~= ANSWER_PREFIX then
      if head ~= OTHER_PREFIX then lastAlert = value end
      return
    end
    local serial = string.match(value, "^%[Marker%] (%d+) ")
    if serial == nil or serial ~= lastSerial then
      lastSerial = serial
      pcall(onAnswer, value)
    end
    -- Put the group alert back, so the group window never shows our line. A "show" line (ours)
    -- is always put back later: the copy that wrote it watches it too.
    local function restore()
      pcall(function() LyShineDataLayerBus.Broadcast.SetData(ANSWER_PATH, lastAlert) end)
    end
    if atOnce and string.match(value, "^%[Marker%] %d+ show ") == nil then
      restore()
    else
      later({}, RESTORE_DELAY, function()
        -- Only while our line is still there: a newer value is not ours to replace.
        local current = nil
        pcall(function() current = element.dataLayer:GetDataFromNode(ANSWER_PATH) end)
        if current == nil or current == value then restore() end
      end)
    end
  end)
end

---------------------------------------------------------------------------------------------
-- The hooks.

local startHover = nil      -- set below markerAtCursor
local function stopHover()
  hoverTimer = hoverTimer + 1
  if hovered ~= nil then setLabel(hovered, false) end
  hovered = nil
end

local function isWorldMap(m)
  local ok, yes = pcall(function()
    return m.sourceType == m.sourceTypes.Map and not m.Properties.IsRespawnMap
  end)
  return ok and yes
end

local function setVisible(m, visible)
  if not isWorldMap(m) then return end
  map = m
  if not visible then
    stopHover()
    closeMenu()
    closePopup()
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
  if loaded then
    drawAll()
  elseif listing == nil then
    askPage(1)
  end
  keepFilterRowsLast()
  setToggleText()
  if startHover ~= nil then startHover() end
end

-- MagicMap:SetIsVisible(isVisible), before the game's code.
function Markers.SetVisible(m, visible)
  local ok = pcall(setVisible, m, visible)
  if not ok then broken = true end
end

-- The marker of ours nearest the cursor, within CLICK_RADIUS viewport pixels.
local function markerAtCursor()
  if not shown then return nil end
  local okCursor, cursor = pcall(function() return CursorBus.Broadcast.GetCursorPosition() end)
  if not okCursor or cursor == nil then return nil end
  local best, bestDistance = nil, CLICK_RADIUS
  for id, icon in pairs(icons) do
    local ok, at = pcall(function() return UiTransformBus.Event.GetViewportPosition(icon) end)
    if ok and at ~= nil then
      local dx, dy = at.x - cursor.x, at.y - cursor.y
      local distance = math.sqrt(dx * dx + dy * dy)
      if distance <= bestDistance then
        best, bestDistance = id, distance
      end
    end
  end
  return best
end

-- The label of the marker under the cursor shows; the others' do not.
local function pollHover(token)
  if token ~= hoverTimer or map == nil then return end
  local id = nil
  if editing == nil and menuAt == nil then id = markerAtCursor() end
  if id ~= hovered then
    if hovered ~= nil then setLabel(hovered, false) end
    hovered = id
    if id ~= nil then setLabel(id, true) end
  end
  later(hoverOwner, HOVER_POLL, function() pollHover(token) end)
end

startHover = function()
  stopHover()
  local token = hoverTimer
  later(hoverOwner, HOVER_POLL, function() pollHover(token) end)
end

-- Whether the cursor is on the waypoint's icon: the game's right-click there removes it
-- (MagicMap:SetOrRemoveWaypoint does the same test).
local function onWaypointIcon(m)
  local on = false
  pcall(function()
    local position = m.dataLayer:GetDataFromNode("Hud.LocalPlayer.WaypointPosition")
    if position == nil or not position:IsFinite() or (position.x <= 0 and position.y <= 0) then return end
    local icon = m.dataLayer:GetDataFromNode("Hud.LocalPlayer.WayPointEntityId")
    if not icon then return end
    local cursor = CursorBus.Broadcast.GetCursorPosition()
    local point = UiTransformBus.Event.ViewportPointToLocalPoint(icon, cursor)
    local width = UiTransform2dBus.Event.GetLocalWidth(icon)
    local height = UiTransform2dBus.Event.GetLocalHeight(icon)
    local y = point.y + height / 2
    on = point.x >= 0 and point.x <= width and y >= 0 and y <= height
  end)
  return on
end

local function isSpectating()
  local ok, yes = pcall(function() return SpectatorUIRequestBus.Broadcast.IsInSpectatorMode() end)
  return ok and yes == true
end

local function rightClick(m)
  if not isWorldMap(m) or not built or broken then return false end
  map = m
  if editing ~= nil then return true end
  if isSpectating() or onWaypointIcon(m) then
    closeMenu()
    return false
  end
  local position = m:GetCursorWorldPosition()
  local id = markerAtCursor()
  if id ~= nil and markers[id] == nil then id = nil end
  if not openMenu(position, id) then return false end
  -- As the game's right-click ends.
  pcall(function() m:OnCameraReleased(m.Properties.RotateCameraHitzone) end)
  return true
end

-- MagicMap:MapRightClick(), before the game's code: true skips the game's waypoint.
function Markers.RightClick(m)
  local ok, handled = pcall(rightClick, m)
  return ok and handled == true
end

-- CompassScreen:CacheAnimations(), before the game's code: once when the compass starts (also
-- after the HUD loads again). Its icon types are set just after, so the markers go on a moment
-- later; the list is asked for if the map has not asked yet.
local function compassReady(c)
  compass = c
  onCompass = {}
  -- A new login: the sim (one serial per sim, from 0) may have restarted since the last answer.
  lastSerial = nil
  observeAnswers(c, false)
  later({}, 1, function()
    if compass ~= c then return end
    if loaded then compassSyncAll() end
  end)
  if not loaded and listing == nil then
    listing = { page = 1 }
    later({}, COMPASS_START_DELAY, function()
      if not loaded then askPage(1) end
    end)
  end
end

function Markers.CompassReady(c)
  pcall(compassReady, c)
end

return Markers
