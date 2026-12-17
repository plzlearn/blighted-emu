-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Smooth gather bar: the speed of the running gather below the gather ring, as "2.45x"
-- (client-patches/smooth-gather-bar, README.md there).
--
-- The sim tells the speed of each gather that starts on the hidden channel: "[Gather] 2.45",
-- the efficiency it times the gather with and that the client's ring runs on (territory
-- gathering bonus included). The card's own data has no efficiency: its times are real
-- seconds, with the speed already in them.
--
-- The patched UpdateCircleProgress (main/30 of the unified interact card) calls Speed.Update
-- with the card and the remaining fill on each change of the gather's amount. A fill that jumps
-- up is a new gather. The speed is shown in the card's TimerText (the timer of the old gather
-- ring, unused under the new one), which the shipped OnGatheringEnd hides again.

local Speed = {}

local Channel = RequireScript("LyShineUI.ProjectNP.Shared.HiddenChannel")

local PREFIX = "[Gather] "
-- Seconds a speed line may come before the gather that it is of is seen to start (the line and
-- the gather's state take different ways to the client).
local EARLY = 2.0
-- How much the remaining fill must go up to be a new gather.
local NEW_GATHER = 0.01

local watching = false
local speed = nil
local speedAt = -100

local function now()
  local ok, t = pcall(os.clock)
  if ok and type(t) == "number" then return t end
  return 0
end

-- The speed of a "[Gather] 2.45" line, or nil.
function Speed.Read(line)
  if type(line) ~= "string" then return nil end
  return tonumber(string.match(line, "^%[Gather%] ([%d%.]+)$"))
end

-- The text shown for speed `value`.
function Speed.Text(value)
  return string.format("%.2fx", value)
end

-- Height of the ring when the layout gives none, and the gap between ring and text.
local RING_HEIGHT = 40
local TEXT_HEIGHT = 16
local GAP = 2

-- Moves the card's TimerText from the ring's middle (where the old ring had its timer) to just
-- below the ring, once per card: its own Y plus half the ring's and half its own height. It
-- also gets the game's UI font: the style of the card's other texts, Nimbus semibold (tan,
-- drop shadow), at the size the text had.
local function place(card)
  if card.npSpeedPlaced then return end
  card.npSpeedPlaced = true
  pcall(function()
    local element = card.Properties.TimerText
    local size = UiTextBus.Event.GetFontSize(element)
    SetTextStyle(element, card.UIStyle.FONT_STYLE_NIMBUS_SEMIBOLD)
    if type(size) == "number" and size > 0 then UiTextBus.Event.SetFontSize(element, size) end
  end)
  pcall(function()
    local element = card.Properties.TimerText
    local ring = UiTransform2dBus.Event.GetLocalHeight(card.Properties.CircleProgress)
    if type(ring) ~= "number" or ring <= 0 then ring = RING_HEIGHT end
    local own = UiTransform2dBus.Event.GetLocalHeight(element)
    if type(own) ~= "number" or own <= 0 then own = TEXT_HEIGHT end
    local y = UiTransformBus.Event.GetLocalPositionY(element)
    UiTransformBus.Event.SetLocalPositionY(element, y + ring / 2 + own / 2 + GAP)
  end)
end

local function heard(value)
  speed = value
  speedAt = now()
end

-- Starts reading the sim's speed lines through `card`'s data layer, once per canvas. A line
-- that came before is taken from the group alert and the alert cleared.
local function watch(card)
  if watching then return end
  watching = true
  local current = nil
  pcall(function() current = card.dataLayer:GetDataFromNode(Channel.PATH) end)
  local early = Speed.Read(current)
  if early ~= nil then
    heard(early)
    pcall(function() LyShineDataLayerBus.Broadcast.SetData(Channel.PATH, "") end)
  end
  pcall(Channel.Watch, card, card, PREFIX, function(line)
    local value = Speed.Read(line)
    if value ~= nil then heard(value) end
  end)
end

local function setText(card, text)
  if card.npSpeedText == text then return end
  card.npSpeedText = text
  pcall(function()
    local element = card.Properties.TimerText
    if text == nil then
      UiElementBus.Event.SetIsEnabled(element, false)
    else
      place(card)
      UiTextBus.Event.SetText(element, text)
      UiElementBus.Event.SetIsEnabled(element, true)
    end
  end)
end

-- The gather of `card` has `percent` of its time left.
function Speed.Update(card, percent)
  watch(card)
  local last = card.npSpeedLastPercent
  card.npSpeedLastPercent = percent
  if last == nil or percent > last + NEW_GATHER then
    card.npSpeedStartedAt = now()
    card.npSpeedText = false -- the shipped end hid the text: set it again
  end
  local startedAt = card.npSpeedStartedAt
  if speed ~= nil and startedAt ~= nil and speedAt >= startedAt - EARLY then
    setText(card, Speed.Text(speed))
  else
    setText(card, nil)
  end
end

return Speed
