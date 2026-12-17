-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Tests of gatherspeed.lua with the game's buses stubbed. Run from the repository root:
--   lua5.1 client-patches/smooth-gather-bar/gatherspeed_test.lua
-- (not shipped: the mod ships only gatherspeed.lua).

local here = arg[0]:match("^(.*)/[^/]*$") or "."

local clock = 0
os.clock = function() return clock end

-- The group alert, and the observers of it.
local alert = ""
local observers = {}
LyShineDataLayerBus = {
  Broadcast = {
    SetData = function(_, value) alert = value end,
  },
}

local function say(line)
  alert = line
  for _, fn in ipairs(observers) do fn(nil, line) end
end

-- The timer text: its text and whether it is shown.
local shown = {}
UiElementBus = { Event = { SetIsEnabled = function(element, on) shown[element].on = on end } }
UiTextBus = { Event = { SetText = function(element, text) shown[element].text = text end } }
-- The font style and size each text got.
local styles, sizes = {}, {}
UiTextBus.Event.GetFontSize = function(element) return sizes[element] end
UiTextBus.Event.SetFontSize = function(element, size) sizes[element] = size end
SetTextStyle = function(element, style)
  styles[element] = style
  sizes[element] = 23
end
-- Element heights and the text's Y.
local heights, ys = {}, {}
UiTransform2dBus = { Event = { GetLocalHeight = function(element) return heights[element] end } }
UiTransformBus = {
  Event = {
    GetLocalPositionY = function(element) return ys[element] or 0 end,
    SetLocalPositionY = function(element, y) ys[element] = y end,
  },
}

RequireScript = function()
  return {
    PATH = "Chat.GroupAlertMessage",
    Watch = function(_, _, prefix, onLine)
      table.insert(observers, function(_, value)
        if string.sub(value, 1, string.len(prefix)) == prefix then
          onLine(value)
          alert = ""
        end
      end)
    end,
  }
end

local Speed = dofile(here .. "/gatherspeed.lua")

local failures = 0
local function check(name, got, want)
  if got ~= want then
    failures = failures + 1
    print(string.format("FAIL %s: got %s, want %s", name, tostring(got), tostring(want)))
  end
end

local function card()
  local timer = {}
  shown[timer] = { on = false }
  return {
    Properties = { TimerText = timer, CircleProgress = "ring" },
    UIStyle = { FONT_STYLE_NIMBUS_SEMIBOLD = "nimbus semibold" },
    dataLayer = { GetDataFromNode = function() return alert end },
  }, shown[timer]
end

check("read", Speed.Read("[Gather] 2.45"), 2.45)
check("read another mod's line", Speed.Read("[Preset] 1"), nil)
check("read no line", Speed.Read(nil), nil)
check("text", Speed.Text(2.75), "2.75x")
check("text rounds", Speed.Text(1.0), "1.00x")

-- A line that came before the first gather is taken, and the alert cleared.
local first, timer = card()
alert = "[Gather] 1.37"
clock = 10
Speed.Update(first, 1.0)
check("early line shown", timer.text, "1.37x")
check("early line shown on", timer.on, true)
-- The text moved below the ring: half the ring (no height given: 40), half its own (16), 2.
check("placed below the ring", ys[first.Properties.TimerText], 30)
check("game font", styles[first.Properties.TimerText], "nimbus semibold")
check("size kept: none known", sizes[first.Properties.TimerText], 23)
check("alert cleared", alert, "")

-- The next gather's line comes a moment after its start.
clock = 20
Speed.Update(first, 0.0)
clock = 30
timer.on = false -- the shipped end hid it
Speed.Update(first, 1.0)
check("before its line: hidden", timer.on, false)
clock = 30.2
say("[Gather] 2.50")
Speed.Update(first, 0.95)
check("late line shown", timer.text, "2.50x")
check("late line shown on", timer.on, true)

-- A chest sends no line: the last gather's speed is not shown.
clock = 50
timer.on = false
Speed.Update(first, 1.0)
check("chest: hidden", timer.on, false)

-- A stopped gather picked up again starts below full but has a new line.
clock = 60
say("[Gather] 3.00")
Speed.Update(first, 0.5)
check("picked up again", timer.text, "3.00x")

check("placed once", ys[first.Properties.TimerText], 30)

-- A card whose layout gives the heights: a 60 high ring and a 20 high text.
local second, secondTimer = card()
second.Properties.CircleProgress = "ring2"
heights.ring2 = 60
heights[second.Properties.TimerText] = 20
sizes[second.Properties.TimerText] = 16
clock = 70
say("[Gather] 1.50")
Speed.Update(second, 1.0)
check("second card shown", secondTimer.text, "1.50x")
check("second card placed", ys[second.Properties.TimerText], 42)
check("second card keeps its size", sizes[second.Properties.TimerText], 16)

if failures > 0 then
  print(failures .. " failure(s)")
  os.exit(1)
end
print("ok")
