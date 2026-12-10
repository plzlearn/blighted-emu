-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Project Undying: weapon mastery presets in the mastery tree window.
-- Module at a NEW path, lyshineui/undying/masterypresets.luac (the launcher registers it in the
-- optimized asset catalog). MasteryTreeWindow:UpdateRespecButton (patched by this mod's part,
-- made by make_presets_toml.py) calls Update(window). README.md says how to build the bundle.
--
-- Everything is in the window; the player never types in chat.
--   * The window's title bar: three preset tabs (copies of the skills screen's horizontal tab,
--     in the Character screen nav bar's style), the selected preset's name and a pencil. The
--     selected tab is the one being looked at; a green check marks the applied preset.
--   * Clicking another tab previews it: the tree's nodes and the Q/R/F icons show that preset,
--     and Apply (with the respec's azoth display: have / cost) shows under the level bar.
--     Clicking the applied tab ends the preview.
--   * The pencil opens a "Rename" popup for the selected tab, built like the game's rename
--     popups: scrim, frame, title, text box with a valid/invalid mark, Confirm and close. While
--     it is open the game's hotkeys are off (SetActionmapsForTextInput), so typing a key never
--     opens another screen. Names are 1 to 10 letters, digits, spaces and -_'.! (as the sim).
-- The module talks to the sim with hidden lines: it sends "!preset <table> ..." through the chat
-- system (the sim takes them and never shows them) and the sim answers on the group alert
-- channel, which the chat window never shows; the answer lands in the data layer
-- (Chat.GroupAlertMessage), where the module reads it and puts the value back as it was.
local Presets = {}

local TABS = 3
local GAP = 6
local ROW_HEIGHT = 40
local PENCIL = 40
-- The tab row's top, from the level bar's bottom offset (measured from screenshots: the bar's
-- offset is not its drawn edge; -39 drew the row 10 units too high, over the level line).
local ROW_BELOW_BAR = -29
local ANSWER_PATH = "Chat.GroupAlertMessage"
local AZOTH_PATH = "Hud.LocalPlayer.Currency.AzothAmount"
local CHAT_CANVAS = "LyShineUI/HUD/Chat/Chat.uicanvas"
local POPUP_CANVAS = "LyShineUI/Popup/Popup.uicanvas"
local EDIT_ICON = "lyshineui/images/icon_edit.dds"
local TAB_STYLE = 4       -- BUTTON_STYLE_PRIMARY_2023: the Character screen's nav bar tabs
local TAB_HEIGHT = 76     -- that style's height (unless the tab says its own)
local TAB_PAD = 24        -- each side of a tab's name
local TAB_WIDTH = 230     -- each preset tab
local TABS_LEFT = 560     -- the first tab's left, from the title bar's left
local HEADER_CHAR = 26    -- about the width of one character of the title font
local HEADER_MAX = 520    -- the name's box until its text is measured
local HEADER_SLACK = 24   -- added to the measured name width (the title's letter spacing)
local HEADER_RIGHT = -60   -- the header's right end, from the right of the title's parent
local CHECK_ICON = "lyshineui/images/icons/misc/icon_requirement_check.dds"
local CROSS_ICON = "lyshineui/images/charactercreation/validationiconbad.dds"
-- The name box marks, as the mount rename popup has them (selectionscreen canvas).
local NAME_GOOD_ICON = "lyshineui/images/charactercreation/validationicongood.dds"
local NAME_MAX = 10
local WAIT_SECONDS = 5
-- The rename popup's size.
local POPUP_W = 700
local POPUP_H = 380

local window = nil
local tabs = {}          -- tab buttons, 1..TABS
local header = nil       -- the selected preset's name, at the right of the window's title bar
local tabSelected = {}   -- whether each tab is drawn selected
local headerRow = nil    -- { anchors, top, bottom }: the weapon title's row, for the name
local tabRow = nil       -- { anchors, top, bottom }: where the tabs sit in the title bar
local overlays = {}      -- an invisible button over each tab: the tab itself does not press

-- The copied tab's icon parts show as empty squares: off.
local TAB_ICON_PARTS = { "ButtonIconHolder", "IconOnlyContainer", "IconSelected", "IconUnselected",
  "ButtonIconValue", "NotificationBadge", "LoadingSpinnerContainer", "ButtonHintHolder" }
local function hideIcons(id)
  for _, name in ipairs(TAB_ICON_PARTS) do
    pcall(function()
      local part = UiElementBus.Event.FindDescendantByName(id, name)
      if part ~= nil and part:IsValid() then UiElementBus.Event.SetIsEnabled(part, false) end
    end)
  end
end
local checks = {}        -- the check mark of each tab (shown on the tab the tree is on)
local pencil = nil
local apply = nil        -- the Apply button and its azoth display (a clone of the respec one)
local applyAzoth = nil
local popup = nil        -- { root, field, confirm, parts = { entity ids } }
local tableIndex = nil   -- the shown tree's position in the ability state
local shownTable = nil   -- the window's tableNameId the tabs are for
local views = {}         -- per table index: { active, cost, names, points, slots }
local previewTab = nil   -- the tab the tree shows when it is not the live tree
local renameTab = nil    -- the tab the rename popup names, while it is open
local waiting = false
local waitedAt = 0
local lastAlert = ""     -- the group alert text that is not ours, put back after each answer
local broken = false
local observing = false
local ticking = nil

local function now()
  local ok, t = pcall(function() return os.clock() end)
  if ok and t then return t end
  return 0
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

-- A crc as a number, whether the game gives a number or a Crc32 value.
local function number(value)
  if type(value) == "number" then return value end
  return tonumber(tostring(value))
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

local function numbers(text)
  local list = {}
  for word in string.gmatch(text or "", "%d+") do
    table.insert(list, tonumber(word))
  end
  return list
end

local function tabName(view, tab)
  local name = view and view.names[tab]
  if name ~= nil and name ~= "" then return name end
  return "Preset " .. tab
end

local function enable(id, on)
  if id ~= nil then pcall(function() UiElementBus.Event.SetIsEnabled(id, on) end) end
end

local function place(id, anchors, left, top, right, bottom)
  UiTransform2dBus.Event.SetAnchors(id, anchors, false, false)
  UiTransform2dBus.Event.SetOffsets(id, UiOffsets(left, top, right, bottom))
end

-- Every node of the shown trees.
local function eachNode(fn)
  for _, tree in pairs(window.MasteryTrees or {}) do
    for _, row in pairs(tree.Rows or {}) do
      for _, node in pairs(row.Nodes or {}) do
        if node.data ~= nil then fn(node) end
      end
    end
  end
end

local function nodeOf(crc)
  local found = nil
  eachNode(function(node)
    if found == nil and number(node.data.id) == crc then found = node end
  end)
  return found
end

-- The tree and the Q/R/F icons as preset `tab` has them.
local function drawPreview(tab)
  local view = views[tableIndex]
  if view == nil then return end
  local owned = {}
  for _, crc in ipairs(view.points[tab] or {}) do owned[crc] = true end
  eachNode(function(node)
    pcall(function()
      if owned[number(node.data.id)] then
        node:SetState(node.STATE_OWNED)
      else
        node:SetState(node.STATE_UNAVAILABLE, node.UNAVAILABLE_REASON_NO_POINTS)
      end
    end)
  end)
  local slots = view.slots[tab] or {}
  for slot = 1, 3 do
    pcall(function()
      local icon = window.Properties["Slot" .. slot .. "Icon"]
      local node = slots[slot] and slots[slot] ~= 0 and nodeOf(slots[slot])
      local path = node and (node.displayIconPath or (node.data and node.data.displayIcon))
      if path ~= nil then
        UiImageBus.Event.SetSpritePathname(icon, path)
        window.ScriptedEntityTweener:Set(icon, { opacity = 1 })
      else
        window.ScriptedEntityTweener:Set(icon, { opacity = 0 })
      end
    end)
  end
end

-- The tree and the icons as they are.
local function drawLive()
  pcall(function() window:ClearSelectedAbilities() end)
  pcall(function() window:UpdateBindedAbilities() end)
end

local function azoth()
  local amount = 0
  pcall(function() amount = window.dataLayer:GetDataFromNode(AZOTH_PATH) or 0 end)
  return amount
end

-- `text` cut short with "..." to fit `room` when its width `width` is more (the width of one
-- character taken as the text's average).
local function fitText(text, width, room)
  if width <= room or string.len(text) == 0 then return text, false end
  local each = width / string.len(text)
  local keep = math.max(1, math.floor(room / each) - 2)
  return (string.gsub(string.sub(text, 1, keep), "%s+$", "")) .. "...", true
end

-- The width of text element `id`'s text; if it cannot be read, a guess from its length (the
-- title font with its wide spacing is about HEADER_CHAR per character).
local function textWidth(id)
  local width = 0
  pcall(function() width = UiTextBus.Event.GetTextSize(id).x end)
  if width == nil or width <= 0 then
    local text = ""
    pcall(function() text = UiTextBus.Event.GetText(id) or "" end)
    width = string.len(text) * HEADER_CHAR
  end
  return width
end

-- The title bar: the selected name at its right (at most HEADER_MAX wide, cut short with
-- "..." past it), and the three tabs at a fixed place, each TAB_WIDTH wide; a name wider than
-- its tab is cut short and shows in full in the tab's tooltip.
local function layoutBar(view, active)
  if tabRow == nil then return end
  if header ~= nil then
    enable(header, view ~= nil)
    if view ~= nil then
      local name = string.upper(tabName(view, previewTab or active))
      pcall(function() UiTextBus.Event.SetText(header, name) end)
      -- The box as wide as the name (right end at the pencil), so nothing rests on the text's
      -- alignment or clips it: the weapon title's text settings differ by resolution.
      pcall(function()
        local width = textWidth(header) + HEADER_SLACK
        local right = HEADER_RIGHT - PENCIL - GAP * 2
        place(header, UiAnchors(1, headerRow.anchors.top, 1, headerRow.anchors.bottom),
          right - width, headerRow.top, right, headerRow.bottom)
      end)
    end
  end
  for tab, button in ipairs(tabs) do
    local left = TABS_LEFT + (tab - 1) * TAB_WIDTH
    local full = tabName(view, tab)
    local cut = false
    pcall(function()
      local shown
      shown, cut = fitText(full, button:GetTextWidth(), TAB_WIDTH - TAB_PAD * 2)
      if cut then button:SetText(shown) end
    end)
    pcall(function()
      place(button.entityId, tabRow.anchors, left, tabRow.top, left + TAB_WIDTH, tabRow.bottom)
      button:SetWidth(TAB_WIDTH)
    end)
    if overlays[tab] ~= nil then
      pcall(function()
        place(overlays[tab].entityId, tabRow.anchors, left, tabRow.top, left + TAB_WIDTH, tabRow.bottom)
        overlays[tab]:SetSize(TAB_WIDTH, tabRow.bottom - tabRow.top)
        overlays[tab]:SetTooltip(cut and full or "Click to preview this preset")
      end)
    end
  end
end

local function refresh()
  local view = views[tableIndex]
  local active = view and view.active
  for tab, button in ipairs(tabs) do
    -- The copied tab's script may start after build (and set its own defaults then): its
    -- style, text and look are given at every redraw.
    pcall(function() button:SetButtonStyle(TAB_STYLE) end)
    pcall(function() button:SetTextAlignment(button.TEXT_ALIGN_CENTER) end)
    pcall(function() button:SetText(tabName(view, tab)) end)
    hideIcons(button.entityId)
    -- The selected tab is the one being looked at (and renamed by the pencil): the previewed
    -- one, else the applied one. The check marks the applied one. OnSelect(true) draws the
    -- selected look without running the callback.
    local selected = (previewTab or active) == tab
    pcall(function()
      if selected then button:OnSelect(true) else button:OnUnselected() end
    end)
    if overlays[tab] ~= nil then
      pcall(function() overlays[tab]:SetEnabled(view ~= nil and not waiting) end)
    end
    enable(checks[tab], active == tab)
  end
  if pencil ~= nil then
    pcall(function() pencil:SetEnabled(view ~= nil and not waiting) end)
  end
  layoutBar(view, active)
  local previewing = previewTab ~= nil and view ~= nil
  enable(apply and apply.entityId, previewing)
  if previewing then
    pcall(function()
      apply:SetEnabled(not waiting)
      if view.cost > 0 and applyAzoth ~= nil then
        apply:SetText("Apply")
        apply:SetTextAlignment(apply.TEXT_ALIGN_LEFT)
        enable(applyAzoth.entityId, true)
        applyAzoth:SetValues(azoth(), view.cost)
      else
        apply:SetText(view.cost > 0 and ("Apply (" .. view.cost .. " azoth)") or "Apply (free)")
        apply:SetTextAlignment(apply.TEXT_ALIGN_CENTER)
        if applyAzoth ~= nil then enable(applyAzoth.entityId, false) end
      end
    end)
  end
  if popup ~= nil then pcall(function() popup.confirm:SetEnabled(not waiting) end) end
end

local function endPreview()
  if previewTab ~= nil then
    previewTab = nil
    drawLive()
  end
end

local function onTab(tab)
  local view = views[tableIndex]
  if view == nil or waiting then return end
  if tab == previewTab or tab == view.active then
    endPreview()
  else
    previewTab = tab
    drawPreview(tab)
  end
  refresh()
end

local function startWait(line)
  waiting = true
  waitedAt = now()
  refresh()
  send(line)
end

local function onApply()
  if previewTab == nil or waiting then return end
  startWait("!preset " .. tableIndex .. " " .. previewTab)
end

-- Whether `name` is a name the sim takes (progression::preset_name): spaces trimmed and runs of
-- them made one, 1 to NAME_MAX characters of letters, digits, spaces and -_'.!. An empty name is
-- refused here, as the mount rename popup refuses one (the sim would give the default name back;
-- typing "Preset 2" does the same).
local function validName(name)
  name = string.gsub(string.gsub(name or "", "^%s+", ""), "%s+$", "")
  name = string.gsub(name, "%s+", " ")
  local length = string.len(name)
  return length >= 1 and length <= NAME_MAX and string.find(name, "^[%w '%.!_%-]+$") ~= nil
end

-- The name box's mark (a green check or a red cross, as the mount rename popup has) and the
-- Confirm button follow the name as it is typed.
local lastChecked = nil
-- `typed` is the text a change notification gave (the box's text may lag while it is edited).
local function checkName(typed)
  if popup == nil or renameTab == nil then return end
  local name = typed
  if type(name) ~= "string" then
    name = ""
    pcall(function() name = UiTextInputBus.Event.GetText(popup.field) or "" end)
  end
  if name == lastChecked then return end
  lastChecked = name
  local ok = validName(name)
  if popup.mark ~= nil then
    pcall(function() UiImageBus.Event.SetSpritePathname(popup.mark, ok and NAME_GOOD_ICON or CROSS_ICON) end)
  end
  pcall(function() popup.confirm:SetEnabled(ok and not waiting) end)
end

-- The rename popup.
local function showPopup(visible)
  if popup == nil then return end
  for _, id in ipairs(popup.parts) do enable(id, visible) end
  pcall(function() SetActionmapsForTextInput(window.canvasId, visible) end)
  if visible then
    pcall(function()
      local view = views[tableIndex]
      local name = view and view.names[renameTab] or ""
      UiTextInputBus.Event.SetText(popup.field, name)
      UiCanvasBus.Event.SetActiveInteractable(window.canvasId, popup.field, true)
      UiTextInputBus.Event.BeginEdit(popup.field)
    end)
    lastChecked = nil
    checkName()
  end
end

local function closePopup()
  if renameTab == nil then return end
  renameTab = nil
  showPopup(false)
end

local function onPencil()
  local view = views[tableIndex]
  if view == nil or waiting or popup == nil then return end
  renameTab = previewTab or view.active
  showPopup(true)
  pcall(function()
    UiTextBus.Event.SetText(popup.title, "RENAME " .. string.upper(tabName(view, renameTab)))
  end)
end

local function onConfirm()
  if renameTab == nil or waiting then return end
  local name = ""
  pcall(function() name = UiTextInputBus.Event.GetText(popup.field) or "" end)
  if not validName(name) then return end
  local tab = renameTab
  closePopup()
  startWait("!preset " .. tableIndex .. " " .. tab .. " name " .. name)
end

-- "[Preset] <table> <active> <serial> <ok> <cost> <names|points|slots|text>"
local function onAnswer(text)
  local index, active, _, ok, cost, rest =
    string.match(text, "^%[Preset%] (%d+) (%d+) (%d+) (%d) (%d+) (.*)$")
  if index == nil then return end
  index = tonumber(index)
  local fields = split(rest, "|")
  local view = { active = tonumber(active), cost = tonumber(cost), names = {}, points = {}, slots = {} }
  for tab = 1, TABS do
    view.names[tab] = fields[tab] or ""
    view.points[tab] = numbers(fields[TABS + tab])
    view.slots[tab] = numbers(fields[2 * TABS + tab])
  end
  local before = views[index]
  views[index] = view
  if index == tableIndex then
    waiting = false
    if ok == "1" and before ~= nil and before.active ~= view.active then
      -- Switched: the window draws the new tree as the points arrive.
      previewTab = nil
      drawLive()
    end
    refresh()
  end
  notify(fields[3 * TABS + 1] or "")
end

local function observeAnswers(w)
  if observing then return end
  observing = true
  pcall(function()
    local current = w.dataLayer:GetDataFromNode(ANSWER_PATH)
    if type(current) == "string" and string.sub(current, 1, 8) ~= "[Preset]"
      and string.sub(current, 1, 8) ~= "[Marker]" then
      lastAlert = current
    end
  end)
  w.dataLayer:RegisterDataObserver(Presets, ANSWER_PATH, function(_, value)
    if type(value) ~= "string" then return end
    if string.sub(value, 1, 8) ~= "[Preset]" then
      -- The map markers' answers are not the group's alert either.
      if string.sub(value, 1, 8) ~= "[Marker]" then lastAlert = value end
      return
    end
    pcall(onAnswer, value)
    -- Put the group alert back, so the group window never shows our line.
    pcall(function() LyShineDataLayerBus.Broadcast.SetData(ANSWER_PATH, lastAlert) end)
  end)
end

-- Where the rows go: under the level bar (the parent of ProgressBarFill), as wide as the bar,
-- in the bar's anchors.
local function rowPlace(w)
  local fill = w.Properties.ProgressBarFill
  if fill == nil then return nil end
  local bar = UiElementBus.Event.GetParent(fill)
  if bar == nil or not bar:IsValid() then return nil end
  local parent = UiElementBus.Event.GetParent(bar)
  local anchors = UiTransform2dBus.Event.GetAnchors(bar)
  local offsets = UiTransform2dBus.Event.GetOffsets(bar)
  if parent == nil or anchors == nil or offsets == nil then return nil end
  return { parent = parent, anchors = anchors, offsets = offsets }
end

local function cloneButton(w, parent, anchors, left, top, width, height, callback)
  local id = UiCanvasBus.Event.CloneElement(w.canvasId, w.Properties.RespecButton, parent, EntityId())
  if id == nil or not id:IsValid() then return nil end
  UiElementBus.Event.SetIsEnabled(id, true)
  place(id, anchors, left, top, left + width, top + height)
  local button = w.registrar:GetEntityTable(id)
  if button == nil then return nil end
  pcall(function() button:SetAnimPositionDuration(0) end)
  pcall(function() button:SetSize(width, height) end)
  pcall(function() button:SetButtonStyle(button.BUTTON_STYLE_DEFAULT) end)
  pcall(function() button:SetTextAlignment(button.TEXT_ALIGN_CENTER) end)
  button:SetCallback(callback, Presets)
  return button
end

-- A copy of element `name` of loaded canvas `path` (or of this canvas when `path` is nil) under
-- `parent`. nil when not found.
local function cloneFrom(w, path, name, parent)
  local canvas = w.canvasId
  if path ~= nil then canvas = UiCanvasManagerBus.Broadcast.FindLoadedCanvasByPathName(path) end
  if canvas == nil or not canvas:IsValid() then return nil end
  local source = UiCanvasBus.Event.FindElementByName(canvas, name)
  if source == nil or not source:IsValid() then return nil end
  local id = UiCanvasBus.Event.CloneElement(w.canvasId, source, parent, EntityId())
  if id == nil or not id:IsValid() then return nil end
  UiElementBus.Event.SetIsEnabled(id, true)
  return id
end

local CENTER = nil
local STRETCH = nil

-- The rename popup, drawn over the window: a scrim that takes the clicks, the popup canvas's
-- frame and close button, a title, the chat window's whisper box and a Confirm button.
local function buildPopup(w)
  local root = w.entityId
  local made = { parts = {} }
  local function keep(id)
    if id ~= nil then table.insert(made.parts, id) end
    return id
  end
  -- Clicks behind the popup are taken; the screen darkens.
  local blocker = keep(cloneFrom(w, nil, "InputBlocker", root))
  if blocker ~= nil then place(blocker, STRETCH, -2000, -2000, 2000, 2000) end
  local scrim = keep(cloneFrom(w, POPUP_CANVAS, "PopupScrim", root))
  if scrim ~= nil then place(scrim, STRETCH, -2000, -2000, 2000, 2000) end
  local frame = cloneFrom(w, POPUP_CANVAS, "FrameMultiBg", root)
  if frame == nil then return nil end
  keep(frame)
  place(frame, CENTER, -POPUP_W / 2, -POPUP_H / 2, POPUP_W / 2, POPUP_H / 2)
  local title = cloneFrom(w, nil, "WeaponTitle", frame)
  if title ~= nil then
    place(title, CENTER, -POPUP_W / 2 + 40, -POPUP_H / 2 + 30, POPUP_W / 2 - 40, -POPUP_H / 2 + 80)
    pcall(function() UiTextBus.Event.SetHorizontalTextAlignment(title, eUiHAlign_Center) end)
    made.title = title
  end
  local divider = cloneFrom(w, POPUP_CANVAS, "Divider", frame)
  if divider ~= nil then
    place(divider, CENTER, -POPUP_W / 2 + 30, -POPUP_H / 2 + 92, POPUP_W / 2 - 30, -POPUP_H / 2 + 98)
  end
  local close = cloneFrom(w, POPUP_CANVAS, "ButtonClose", frame)
  if close ~= nil then
    place(close, CENTER, POPUP_W / 2 - 40, -POPUP_H / 2 - 20, POPUP_W / 2 + 24, -POPUP_H / 2 + 44)
    made.close = close
    -- The close button presses only through its own popup's script: an invisible button of
    -- ours (as Confirm, which presses) lies over it and closes the popup.
    local over = cloneButton(w, frame, CENTER, POPUP_W / 2 - 40, -POPUP_H / 2 - 20, 64, 64, closePopup)
    if over ~= nil then
      pcall(function() over:SetText("") end)
      pcall(function() UiFaderBus.Event.SetFadeValue(over.entityId, 0) end)
      -- The hover reaches ours, not the X: hand it on, so the X's gold highlight fades in as on
      -- the game's popups (its own OnHover, or the fade of its focus image).
      local focusImage = nil
      pcall(function() focusImage = UiElementBus.Event.FindChildByName(close, "CloseButtonIconFocus") end)
      local function hover(on)
        local done = pcall(function()
          local x = w.registrar:GetEntityTable(close)
          if on then x:OnHover() else x:OnUnhover() end
        end)
        if not done and focusImage ~= nil then
          pcall(function()
            w.ScriptedEntityTweener:Play(focusImage, 0.15, { opacity = on and 1 or 0, ease = "QuadOut" })
          end)
        end
      end
      pcall(function() over:SetFocusCallback(function() hover(true) end, Presets) end)
      pcall(function() over:SetUnfocusCallback(function() hover(false) end, Presets) end)
    end
  end
  local field = cloneFrom(w, CHAT_CANVAS, "WhisperTextField", frame)
  if field == nil then return nil end
  place(field, CENTER, -270, -30, 270, 22)
  for _, name in ipairs({ "AnimationSpinner", "WhisperTextTip" }) do
    pcall(function()
      local child = UiElementBus.Event.FindChildByName(field, name)
      if child ~= nil and child:IsValid() then UiElementBus.Event.SetIsEnabled(child, false) end
    end)
  end
  pcall(function()
    local hint = UiElementBus.Event.FindChildByName(field, "WhisperPlaceholderText")
    -- The chat script hides this hint while the box has text; without it the hint would show
    -- through the name, so it is off (the box opens with the current name in it).
    if hint ~= nil and hint:IsValid() then
      UiTextBus.Event.SetText(hint, "")
      UiElementBus.Event.SetIsEnabled(hint, false)
    end
  end)
  -- One character past the longest name, so a name too long is seen (and marked) as one.
  pcall(function() UiTextInputBus.Event.SetMaxStringLength(field, NAME_MAX + 1) end)
  -- The name's mark, at the box's right end.
  pcall(function()
    local mark = cloneFrom(w, POPUP_CANVAS, "CloseButtonIcon", field)
    if mark ~= nil then
      place(mark, UiAnchors(1, 0.5, 1, 0.5), -36, -12, -12, 12)
      made.mark = mark
    end
  end)
  -- Enter confirms; each change checks the name (the tick checks it too).
  pcall(function()
    made.enter = UiTextInputNotificationBus.Connect({
      OnTextInputEnter = function() pcall(onConfirm) end,
      -- Called as handler:OnTextInputChange(text) or with the text alone: take the string given.
      OnTextInputChange = function(a, b)
        local text = type(b) == "string" and b or (type(a) == "string" and a or nil)
        pcall(checkName, text)
      end,
      OnTextInputEndEdit = function() pcall(checkName) end,
    }, field)
  end)
  made.field = field
  local confirm = cloneButton(w, frame, CENTER, -140, POPUP_H / 2 - 90, 280, 50, onConfirm)
  if confirm == nil then return nil end
  pcall(function() confirm:SetText("Confirm") end)
  pcall(function() confirm:SetButtonStyle(confirm.BUTTON_STYLE_CTA) end)
  made.confirm = confirm
  made.root = frame
  for _, id in ipairs(made.parts) do enable(id, false) end
  return made
end

local function build(w)
  CENTER = UiAnchors(0.5, 0.5, 0.5, 0.5)
  STRETCH = UiAnchors(0, 0, 1, 1)
  local row = rowPlace(w)
  if row == nil then return false end
  -- The title bar: the preset tabs (copies of the skills screen's horizontal tab) from its
  -- middle, and the selected preset's name (a copy of the weapon title) with the pencil after
  -- it at its right end.
  local source = UiCanvasBus.Event.FindElementByName(w.canvasId, "WeaponTitle")
  if source == nil or not source:IsValid() then return false end
  local bar = UiElementBus.Event.GetParent(source)
  local ta = UiTransform2dBus.Event.GetAnchors(source)
  local to = UiTransform2dBus.Event.GetOffsets(source)
  local mid = (to.top + to.bottom) / 2
  pcall(function()
    local id = cloneFrom(w, nil, "WeaponTitle", bar)
    if id == nil then return end
    place(id, UiAnchors(1, ta.top, 1, ta.bottom), HEADER_RIGHT - PENCIL - GAP * 2 - HEADER_MAX - 40, to.top,
      HEADER_RIGHT - PENCIL - GAP * 2, to.bottom)
    pcall(function() UiTextBus.Event.SetHorizontalTextAlignment(id, eUiHAlign_Right) end)
    -- Text past the box shows instead of being clipped, on one line.
    pcall(function() UiTextBus.Event.SetOverflowMode(id, eUiTextOverflowMode_OverflowText) end)
    pcall(function() UiTextBus.Event.SetWrapText(id, eUiTextWrapTextSetting_NoWrap) end)
    pcall(function() UiTextBus.Event.SetShrinkToFit(id, eUiTextShrinkToFit_None) end)
    headerRow = { anchors = ta, top = to.top, bottom = to.bottom }
    UiTextBus.Event.SetText(id, "")
    header = id
  end)
  local tabAnchors = UiAnchors(0, ta.top, 0, ta.bottom)
  for tab = 1, TABS do
    local id = cloneFrom(w, nil, "TabbedListButtonHorizontal", bar)
    if id == nil then return false end
    local button = w.registrar:GetEntityTable(id)
    if button == nil then return false end
    pcall(function() button:SetButtonStyle(TAB_STYLE) end)
    hideIcons(id)
    local height = TAB_HEIGHT
    tabRow = { anchors = tabAnchors, top = mid - height / 2, bottom = mid + height / 2, bar = bar }
    local left = TABS_LEFT + (tab - 1) * TAB_WIDTH
    place(id, tabAnchors, left, tabRow.top, left + TAB_WIDTH, tabRow.bottom)
    pcall(function() button:SetTextAlignment(button.TEXT_ALIGN_CENTER) end)
    pcall(function() button:SetTooltip("Click to preview this preset") end)
    pcall(function() button:SetCallback(function() onTab(tab) end, Presets) end)
    tabs[tab] = button
    -- A green check at the left of the applied preset's tab.
    pcall(function()
      local check = cloneFrom(w, POPUP_CANVAS, "CloseButtonIcon", id)
      if check ~= nil then
        place(check, UiAnchors(0, 0.5, 0, 0.5), 8, -10, 28, 10)
        UiImageBus.Event.SetSpritePathname(check, CHECK_ICON)
        UiElementBus.Event.SetIsEnabled(check, false)
        checks[tab] = check
      end
    end)
  end
  -- The invisible buttons over the tabs (made after them, so on top), handing the hover on.
  for tab = 1, TABS do
    local over = cloneButton(w, bar, tabAnchors, TABS_LEFT + (tab - 1) * TAB_WIDTH, tabRow.top, TAB_WIDTH,
      tabRow.bottom - tabRow.top, function() onTab(tab) end)
    if over ~= nil then
      pcall(function() over:SetText("") end)
      pcall(function() UiFaderBus.Event.SetFadeValue(over.entityId, 0) end)
      pcall(function() over:SetTooltip("Click to preview this preset") end)
      local button = tabs[tab]
      pcall(function() over:SetFocusCallback(function() pcall(function() button:OnFocus() end) end, Presets) end)
      -- The tab's unfocus fades its selected look too: a selected tab gets it back.
      pcall(function()
        over:SetUnfocusCallback(function()
          pcall(function() button:OnUnfocus() end)
          local view = views[tableIndex]
          if view ~= nil and (previewTab or view.active) == tab then
            pcall(function() button:OnSelect(true) end)
          end
        end, Presets)
      end)
      overlays[tab] = over
    end
  end
  local pencilAnchors = UiAnchors(1, ta.top, 1, ta.bottom)
  pencil = cloneButton(w, bar, pencilAnchors, HEADER_RIGHT - PENCIL, mid - PENCIL / 2, PENCIL, PENCIL, onPencil)
  if pencil == nil then return false end
  pcall(function() pencil:SetText("") end)
  pcall(function() pencil:SetTooltip("Rename preset") end)
  -- The button's own icon does not show on this button: a plain image (the popup's close icon,
  -- given the game's edit icon) on top of it.
  pcall(function()
    local icon = cloneFrom(w, POPUP_CANVAS, "CloseButtonIcon", pencil.entityId)
    if icon ~= nil then
      place(icon, CENTER, -11, -11, 11, 11)
      UiImageBus.Event.SetSpritePathname(icon, EDIT_ICON)
    end
  end)
  -- Apply goes where the tab row was, under the progress bar.
  local o = row.offsets
  local below = o.bottom + ROW_BELOW_BAR
  -- Apply, the row's width (clicking the applied tab ends a preview).
  local applyWidth = o.right - o.left
  apply = cloneButton(w, row.parent, row.anchors, o.left, below, applyWidth, ROW_HEIGHT, onApply)
  if apply == nil then return false end
  pcall(function()
    apply:SetTooltip("Switch the tree to this preset; the tree you leave is kept in its own tab")
  end)
  pcall(function()
    local id = cloneFrom(w, nil, "AzothTextContainer", apply.entityId)
    if id ~= nil then
      place(id, UiAnchors(1, 0.5, 1, 0.5), -208, -25, -8, 25)
      applyAzoth = w.registrar:GetEntityTable(id)
    end
  end)
  enable(apply.entityId, false)
  local ok, made = pcall(buildPopup, w)
  if ok then popup = made end
  return true
end

local function onTick()
  local w = window
  if w == nil then return end
  pcall(checkName)
  local visible = false
  pcall(function() visible = w:GetVisible() end)
  if not visible or w.tableNameId ~= shownTable then
    closePopup()
    if previewTab ~= nil then
      previewTab = nil
      refresh()
    end
    return
  end
  -- A click on a node draws the live tree again: the preview is over.
  if previewTab ~= nil and w.selectedAbilityIds ~= nil and next(w.selectedAbilityIds) ~= nil then
    previewTab = nil
    pcall(function() w:UpdateBindedAbilities() end)
    refresh()
  end
  if waiting and now() - waitedAt > WAIT_SECONDS then
    waiting = false
    refresh()
  end
end

-- The module's tick, connected as the game's elements connect theirs: through the window's
-- BusConnect (BaseElement: the deferred UI tick), with a table of ours standing for an element
-- (the pencil's entity). TickBus.Connect never ticked (serial 31).
local function startTick(w)
  if ticking ~= nil then return end
  ticking = {}
  -- Two ways, as neither is known to tick: TickBus with no address, and the window's own
  -- BusConnect (the deferred UI tick) with a table of ours that has the window's methods.
  -- onTick may then run twice a frame; it does nothing twice.
  local handler = { OnTick = function() pcall(onTick) end }
  pcall(function() ticking.engine = TickBus.Connect(handler) end)
  pcall(function()
    local element = setmetatable({
      entityId = pencil.entityId,
      pendingTickBusHandler = false,
      tickBusHandler = false,
      OnTick = function() pcall(onTick) end,
    }, { __index = w })
    ticking.ui = w.BusConnect(element, DynamicBus.UITickBus)
  end)
end

local function update(w)
  if w.tableNameId == nil then return end
  -- Never during the character screen's setup: only while the window shows a tree. A hidden
  -- window closes the rename popup (its hotkeys come back) even without the tick.
  if not w:GetVisible() then
    closePopup()
    return
  end
  if broken then return end
  if #tabs == 0 then
    local ok, made = pcall(build, w)
    if not ok or not made then
      broken = true
      return
    end
    observeAnswers(w)
    startTick(w)
  end
  if shownTable == w.tableNameId then return end
  local index = CharacterAbilityRequestBus.Event.GetSelectedTableIndexFromTableName(w.playerEntityId, w.tableNameId)
  if index == nil then return end
  shownTable = w.tableNameId
  tableIndex = index
  previewTab = nil
  closePopup()
  waiting = false
  refresh()
  send("!preset " .. index)
end

-- Called (patched) at the start of MasteryTreeWindow:UpdateRespecButton, which runs when the
-- window shows a tree and when its points change.
function Presets.Update(w)
  window = w
  local ok = pcall(update, w)
  if not ok then shownTable = nil end
end

return Presets
