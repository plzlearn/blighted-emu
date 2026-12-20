-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Project NP: the hidden channel between our client mods and the sim, shared by the mods
-- that list it in their mod.toml (`shared = ["hidden-channel"]`). It is shipped once, as
-- lyshineui/projectnp/shared/hiddenchannel.luac:
--   local Channel = RequireScript("LyShineUI.ProjectNP.Shared.HiddenChannel")
--
-- A mod sends "!<command> ..." through the chat system. The sim takes such lines and never
-- shows them, and answers on the group alert channel (Chat.GroupAlertMessage), which the chat
-- window never shows. A mod's answers start with its own prefix, "[Word] " ("[Preset] ",
-- "[Marker] "). The mod reads its answer and puts the group alert back as it was, so the group
-- window never shows our line.
--
-- Each canvas's script loads modules in its own Lua environment, so every mod (and every copy
-- of a mod: the map markers run one for the map and one for the compass) has its own copy of
-- this module and its own idea of the group alert. A copy that sees another mod's line leaves
-- it alone: that mod puts the alert back.
--
-- With ProjectNP's native extension in the game (the global table ProjectNP, native/README.md)
-- and its link to the sim up, Send puts the line on the extension's channel for mod lines
-- instead, never through chat, and the sim answers that mod there until the mod's next line by
-- chat (bins/sim/src/world/extension.rs). Without them it goes as chat, as above. Watch reads
-- both ways. The sim also pushes live state topics there (WatchState, State).
local Channel = {}

Channel.PATH = "Chat.GroupAlertMessage"
-- The extension's channel for mod lines (nw_extension::CHANNEL_LINES).
Channel.LINES = 2
-- The extension's channel for the sim's live state (nw_extension::CHANNEL_STATE): each message
-- is "<topic>\n<value>".
Channel.STATE = 3
-- Seconds between reads of the extension's channel.
local POLL = 0.1

local timing = nil

-- Whether `value` is one of our hidden lines, of any mod: "[Word] ...".
function Channel.IsHidden(value)
  return type(value) == "string" and string.match(value, "^%[%a+%] ") ~= nil
end

-- Sends `line` to the sim through the chat system (the sim never shows it), whatever the
-- extension. It goes as area
-- chat, not global: the client refuses to send global (and trade) chat while the account is in
-- probation (younger than javelin.account-probation-time-hours, 72), also in its own code under
-- this bus call, and then every line of ours was lost (live 2026-12-13: a 15-hour-old account
-- with the game master rank still got "...older than 72 hours" for global). Area chat is never
-- blocked by probation.
function Channel.SendChat(line)
  pcall(function()
    ChatComponentBus.Broadcast.SendChatMessage(eChatMessageType_Area, line, "", vector_ItemDescriptor())
  end)
end

-- The extension's table while its link to the sim is up, else nil.
local function Extension()
  local native = nil
  pcall(function()
    if type(ProjectNP) == "table" and ProjectNP.Connected() == 1 then native = ProjectNP end
  end)
  return native
end

-- Sends `line` ("!word ...") to the sim: on the extension's channel when its link is up (the
-- sim then answers this mod there), else through chat (SendChat).
function Channel.Send(line)
  local native = Extension()
  local sent = false
  if native ~= nil then pcall(function() sent = native.Send(Channel.LINES, line) == 1 end) end
  if not sent then Channel.SendChat(line) end
end

-- The live shop's name for Send (it was first to use the channel).
Channel.SendDirect = Channel.Send

-- A minor notification (the sim's answer text, a refusal), when there is text.
function Channel.Notify(text)
  if text == nil or text == "" then return end
  pcall(function()
    local data = NotificationData()
    data.type = "Minor"
    data.text = text
    UiNotificationsBus.Broadcast.EnqueueNotification(data)
  end)
end

-- Runs `fn` after `seconds` through the game's timer (a module's own tick never ran); at once
-- without one. A new delay of an owner may replace its last, so give each purpose its owner.
function Channel.Later(owner, seconds, fn)
  if timing == nil then
    pcall(function() timing = RequireScript("LyShineUI._Common.TimingUtils") end)
  end
  local ok = timing ~= nil and pcall(function() timing:Delay(seconds, owner, function() pcall(fn) end) end)
  if not ok then pcall(fn) end
end

-- Watches the answers starting with `prefix` through `element`'s data layer, registered as
-- `owner` (the mod's table). `onLine(line)` gets each one; then the group alert is put back.
-- `restoreDelay(line)` (optional) gives seconds to wait first, or nil for at once: a copy that
-- shares the channel with another copy of the same mod waits, so the other still sees the line.
-- A delayed put-back is skipped when a newer value came meanwhile.
function Channel.Watch(element, owner, prefix, onLine, restoreDelay)
  Channel.WatchDirect(prefix, onLine)
  local lastAlert = ""
  pcall(function()
    local current = element.dataLayer:GetDataFromNode(Channel.PATH)
    if type(current) == "string" and not Channel.IsHidden(current) then lastAlert = current end
  end)
  local size = string.len(prefix)
  element.dataLayer:RegisterDataObserver(owner, Channel.PATH, function(_, value)
    if type(value) ~= "string" then return end
    if string.sub(value, 1, size) ~= prefix then
      -- Another mod's line is not the group's alert; a real alert is kept to put back.
      if not Channel.IsHidden(value) then lastAlert = value end
      return
    end
    pcall(onLine, value)
    local function restore()
      pcall(function() LyShineDataLayerBus.Broadcast.SetData(Channel.PATH, lastAlert) end)
    end
    local delay = nil
    if restoreDelay ~= nil then
      local ok, seconds = pcall(restoreDelay, value)
      if ok then delay = seconds end
    end
    if delay == nil then
      restore()
    else
      Channel.Later({}, delay, function()
        local current = nil
        pcall(function() current = element.dataLayer:GetDataFromNode(Channel.PATH) end)
        if current == nil or current == value then restore() end
      end)
    end
  end)
end

-- Reads the lines starting with `prefix` that come on the extension's channel, from now on, and
-- gives each to `onLine(line)`. Each canvas has its own Lua, so each copy keeps its own place; the
-- extension keeps the lines a while for all of them. Nothing runs without the extension or the
-- game's timer.
function Channel.WatchDirect(prefix, onLine)
  local size = string.len(prefix)
  Channel.Follow(Channel.LINES, function(line)
    if string.sub(line, 1, size) == prefix then pcall(onLine, line) end
  end)
end

-- Gives each message of extension channel `channel` that comes from now on to `onMessage(text)`,
-- read every POLL seconds through the game's timer. Messages kept from before are skipped.
-- Nothing runs without the extension or the timer.
function Channel.Follow(channel, onMessage)
  if type(ProjectNP) ~= "table" then return end
  if timing == nil then
    pcall(function() timing = RequireScript("LyShineUI._Common.TimingUtils") end)
  end
  if timing == nil then return end
  local after = 0
  pcall(function()
    while true do
      local number = ProjectNP.Receive(channel, after)
      if number == nil then break end
      after = number
    end
  end)
  local owner = {}
  local function poll()
    pcall(function()
      while true do
        local number, text = ProjectNP.Receive(channel, after)
        if number == nil then break end
        after = number
        pcall(onMessage, text)
      end
    end)
    pcall(function() timing:Delay(POLL, owner, poll) end)
  end
  pcall(function() timing:Delay(POLL, owner, poll) end)
end

-- The topic and the value of state message `text`.
local function TopicOf(text)
  local at = string.find(text, "\n", 1, true)
  if at == nil then return nil, nil end
  return string.sub(text, 1, at - 1), string.sub(text, at + 1)
end

-- The latest value of live state topic `topic` that the extension still keeps, else nil.
function Channel.State(topic)
  if type(ProjectNP) ~= "table" then return nil end
  local value = nil
  pcall(function()
    local after = 0
    while true do
      local number, text = ProjectNP.Receive(Channel.STATE, after)
      if number == nil then break end
      after = number
      local name, current = TopicOf(text)
      if name == topic then value = current end
    end
  end)
  return value
end

-- Gives each new value of live state topic `topic` that the sim pushes from now on to
-- `onValue(value)`: a value that changed, or every topic again after a move to another sim.
function Channel.WatchState(topic, onValue)
  Channel.Follow(Channel.STATE, function(text)
    local name, value = TopicOf(text)
    if name == topic then pcall(onValue, value) end
  end)
end

-- Puts `line` (a "[Word] ..." line of ours) on the channel for another canvas's copy of a mod
-- to read through its Watch, which puts the group alert back. Should no copy read it (none is
-- loaded: the main menu), the alert seen through `element`'s data layer is put back after
-- `seconds` (0.2 by default), unless a newer value came meanwhile.
function Channel.Post(element, line, seconds)
  local before = ""
  pcall(function()
    local current = element.dataLayer:GetDataFromNode(Channel.PATH)
    if type(current) == "string" and not Channel.IsHidden(current) then before = current end
  end)
  pcall(function() LyShineDataLayerBus.Broadcast.SetData(Channel.PATH, line) end)
  Channel.Later({}, seconds or 0.2, function()
    local current = nil
    pcall(function() current = element.dataLayer:GetDataFromNode(Channel.PATH) end)
    if current == line then
      pcall(function() LyShineDataLayerBus.Broadcast.SetData(Channel.PATH, before) end)
    end
  end)
end

return Channel
