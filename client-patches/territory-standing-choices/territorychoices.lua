-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Territory standing choices: the reward popup offers every territory bonus that is not at its
-- most points, not only the 3 or 4 bonuses of the rank (client-patches/territory-standing-choices,
-- README.md there).
--
-- The shipped popup (lyshineui/territory/territorystanding/territorybonuspopup.luac) calls
-- UpdateAvailableRewards when it opens and after each pick. The patch replaces that function
-- with a call to Choices.UpdateAvailableRewards(popup, TerritoryDataHandler). The patch tool
-- cannot keep the shipped body (it holds a CLOSURE), so on any error this module shows the
-- rank's own rewards as the shipped function did.

local Choices = {}

local Channel = RequireScript("LyShineUI.ProjectNP.Shared.HiddenChannel")

-- Every ProgressionPointData row of PoolCategory Territory, in the order the cards are shown.
local BONUSES = {
  "TB_GainStorage",
  "TB_GainGatherRate",
  "TB_GainStanding",
  "TB_GainXP",
  "TB_GainFactionRep",
  "TB_GainHousePoints",
  "TB_TaxStations",
  "TB_TaxTradingPost",
  "TB_TaxProperty",
  "TB_PurchaseHouse",
}

local PLAYER_PATH = "Hud.LocalPlayer.HudComponent.PlayerEntityId"
local CARD_GAP = 30          -- the shipped gap between two cards
local PER_ROW = 5            -- the most cards in one row
local EXTRA_HEIGHT = 120     -- how far two rows may reach below the rewards area (live 2026-12-13:
                             -- reaching above ran into the header; 200 below would reach Back)
local SLIDE_SECONDS = 0.4    -- the shipped slide-in
local SLIDE_STAGGER = 0.06   -- delay between two cards' slide-ins (shipped 0.1 for 4 cards)
local CLONE_WAIT = 0.15      -- a fresh card's script starts after the copy is made

-- How GetUiProgressionPointData takes its arguments, once a call matched a shipped entry:
-- nil not tried yet, false unusable, else the index into PROBES.
local probeMode = nil
local PROBES = {
  function(player, territory, point)
    return ProgressionPointRequestBus.Event.GetUiProgressionPointData(player, territory, point, true)
  end,
  function(player, territory, point)
    return ProgressionPointRequestBus.Event.GetUiProgressionPointData(player, point, territory, true)
  end,
}

local function crc(text)
  return Math.CreateCrc32(tostring(text))
end

-- The static row of point `id` (a Crc32), or nil.
local function static(player, id)
  local ok, data = pcall(function()
    return ProgressionPointRequestBus.Event.GetStaticProgressionPointData(player, id)
  end)
  if ok then
    return data
  end
  return nil
end

-- The TerritoryBonusCategory of point `id`: the key that matches shipped entries to our list
-- (a Crc32 userdata may not compare equal to another one of the same value).
local function category(player, id)
  local data = static(player, id)
  if data == nil then
    return nil
  end
  return data.territoryBonusCategory
end

local function probeWith(mode, player, territory, point, wanted)
  local ok, data = pcall(PROBES[mode], player, territory, point)
  if not ok or data == nil then
    return nil
  end
  local value, can = nil, nil
  pcall(function()
    value = data.upgradeValue
    can = data.canUpgrade
  end)
  if type(value) ~= "number" or type(can) ~= "boolean" then
    return nil
  end
  if category(player, data.id) ~= wanted then
    return nil
  end
  return { upgradeValue = value, canUpgrade = can }
end

-- Learns how to call GetUiProgressionPointData by asking for a bonus the shipped list holds and
-- comparing the answers. A mode that gives another value or state is never used.
local function calibrate(player, territory, known)
  if probeMode ~= nil or known == nil then
    return
  end
  for mode = 1, #PROBES do
    local data = probeWith(mode, player, territory, known.point, known.category)
    if data ~= nil and data.upgradeValue == known.upgradeValue
        and data.canUpgrade == known.canUpgrade then
      probeMode = mode
      return
    end
  end
  probeMode = false
end

-- The point data list for TerritoryDataHandler:ProgressionPointsToRewards: one entry per bonus
-- that is not at its most points. `blank[i]` marks an entry whose card shows no value (the
-- client gives values only for the rank's own bonuses, and GetUiProgressionPointData did not
-- answer).
function Choices.Collect(player, territoryId, rank)
  local territory = crc(territoryId)
  local shipped = ProgressionPointRequestBus.Event.GetAvailableProgressionPointsData(
    player, territory, true)
  local byCategory = {}
  local known = nil
  for i = 1, #shipped do
    local entry = shipped[i]
    local key = category(player, entry.id)
    if key ~= nil then
      byCategory[key] = entry
      if known == nil and entry.canUpgrade then
        known = {
          point = entry.id,
          category = key,
          upgradeValue = entry.upgradeValue,
          canUpgrade = entry.canUpgrade,
        }
      end
    end
  end
  calibrate(player, territory, known)

  local entries, blank = {}, {}
  for _, name in ipairs(BONUSES) do
    local point = crc(name)
    local data = static(player, point)
    if data ~= nil then
      local key = data.territoryBonusCategory
      local needed = data.requiredProgressionLevel or 0
      local locked = rank < needed
      local entry = nil
      local noValue = false
      local found = byCategory[key]
      if found ~= nil then
        entry = { id = found.id, upgradeValue = found.upgradeValue, canUpgrade = found.canUpgrade }
      else
        local answer = nil
        if probeMode then
          answer = probeWith(probeMode, player, territory, point, key)
        end
        if answer ~= nil then
          entry = { id = point, upgradeValue = answer.upgradeValue, canUpgrade = answer.canUpgrade }
        else
          -- No value known: the card shows the bonus without "(now -> next)". The server
          -- refuses a bonus at its MaxLevel, the cap the client cannot see here.
          entry = { id = point, upgradeValue = 0, canUpgrade = not locked }
          noValue = true
        end
      end
      -- A bonus that cannot take a point while its rank is reached is at its most points:
      -- it is left out. One that needs a higher rank stays, greyed, with the shipped reason.
      if entry.canUpgrade or locked then
        table.insert(entries, entry)
        blank[#entries] = noValue
      end
    end
  end
  return entries, blank
end

-- Enough cards for `count` rewards; true when new ones were made (their scripts start later).
local function ensureCards(popup, count)
  local made = false
  while #popup.clonedRewards < count do
    local card = CloneUiElement(popup.canvasId, popup.registrar, popup.Properties.RewardCardPrototype,
      popup.Properties.RewardsContainer, true)
    if card == nil then
      break
    end
    UiElementBus.Event.SetIsEnabled(card.entityId, false)
    table.insert(popup.clonedRewards, card)
    made = true
  end
  return made
end

-- The shipped token count and territory name texts; returns the territory's name key and
-- whether this is the last token.
local function updateTexts(popup, handler)
  local standing = handler:GetTerritoryStanding(popup.territoryId)
  local definition = TerritoryDefinitionsDataManagerBus.Broadcast.GetTerritoryDefinition(
    popup.territoryId)
  local nameKey = definition.nameLocalizationKey
  local title = GetLocalizedReplacementText("@ui_territory_tokens", { territory = nameKey })
  UiTextBus.Event.SetTextWithFlags(popup.Properties.TokenCount, tostring(standing.tokens),
    eUiTextSet_SetAsIs)
  UiTextBus.Event.SetTextWithFlags(popup.Properties.TerritoryName, title, eUiTextSet_SetAsIs)
  return nameKey, standing.tokens == 1
end

-- Rows of at most PER_ROW cards, as even as possible: 10 gives 5 and 5, 9 gives 5 and 4.
function Choices.Rows(count)
  local rows = math.max(1, math.ceil(count / PER_ROW))
  local sizes = {}
  local left = count
  for row = 1, rows do
    local size = math.ceil(left / (rows - row + 1))
    sizes[row] = size
    left = left - size
  end
  return sizes
end

-- Each card's center in the rewards area (unscaled), and the scale of the area so all fit:
-- area `width` x `height`, cards `cardWidth` x `cardHeight`. One row sits in the middle; two
-- rows start at the top, and the area is scaled about its top edge, so they grow downward.
function Choices.Layout(count, width, height, cardWidth, cardHeight)
  local sizes = Choices.Rows(count)
  local widest = 0
  for _, size in ipairs(sizes) do
    widest = math.max(widest, size)
  end
  local rows = #sizes
  local needWidth = widest * cardWidth + (widest - 1) * CARD_GAP
  local needHeight = rows * cardHeight + (rows - 1) * CARD_GAP
  local scale = 1
  if needWidth > 0 then
    scale = math.min(scale, width / needWidth)
  end
  if rows > 1 and needHeight > 0 then
    scale = math.min(scale, (height + EXTRA_HEIGHT) / needHeight)
  end
  local top = 0
  if rows == 1 then
    top = (height - cardHeight) / 2
  end
  local spots = {}
  for row, size in ipairs(sizes) do
    local y = top + cardHeight / 2 + (row - 1) * (cardHeight + CARD_GAP)
    for column = 1, size do
      local x = width / 2 + (column - (size + 1) / 2) * (cardWidth + CARD_GAP)
      table.insert(spots, { x = x, y = y })
    end
  end
  return spots, scale
end

-- Shows the rewards: as the shipped function, with any number of cards in rows, the rewards
-- area scaled so they fit (the cards' own hover and pick animations scale the cards).
local function present(popup, nameKey, current)
  local container = popup.Properties.RewardsContainer
  local width = UiTransform2dBus.Event.GetLocalWidth(container)
  local height = UiTransform2dBus.Event.GetLocalHeight(container)
  local cardWidth = UiTransform2dBus.Event.GetLocalWidth(popup.Properties.RewardCardPrototype)
  local cardHeight = UiTransform2dBus.Event.GetLocalHeight(popup.Properties.RewardCardPrototype)
  local rewards = popup.rewardsData
  local spots, scale = Choices.Layout(#rewards, width, height, cardWidth, cardHeight)
  UiTransformBus.Event.SetPivot(container, Vector2(0.5, 0))
  UiTransformBus.Event.SetScale(container, Vector2(scale, scale))

  for index, card in ipairs(popup.clonedRewards) do
    popup.ScriptedEntityTweener:Stop(card.entityId)
    pcall(function() card:SetIsClickable(false) end)
    local reward = rewards[index]
    if reward ~= nil then
      local spot = spots[index]
      UiElementBus.Event.SetIsEnabled(card.entityId, true)
      card:SetIsSelected(false)
      card:SetBonusRewardData(reward, current[reward.stat], popup, popup.OnRewardSelected, nameKey)
      UiFaderBus.Event.SetFadeValue(card.entityId, 1)
      UiTransformBus.Event.SetPivot(card.entityId, Vector2(0.5, 0.5))
      UiTransformBus.Event.SetScale(card.entityId, Vector2(1, 1))
      UiTransform2dBus.Event.SetAnchorsScript(card.entityId, UiAnchors(0, 0, 0, 0))
      UiTransformBus.Event.SetLocalPosition(card.entityId, Vector2(width * 2, spot.y))
      popup.ScriptedEntityTweener:Play(card.entityId, SLIDE_SECONDS, {
        delay = (index - 1) * SLIDE_STAGGER,
        x = spot.x,
        ease = "QuadOut",
        onComplete = function()
          card:SetIsClickable(true)
        end,
      })
    else
      UiElementBus.Event.SetIsEnabled(card.entityId, false)
    end
  end
end

-- Every bonus that can take a point, as reward cards.
local function everyBonus(popup, handler)
  local player = popup.dataLayer:GetDataFromNode(PLAYER_PATH)
  local territoryId = popup.territoryId
  local rank = handler:GetTerritoryStandingRank(territoryId) or 0
  local entries, blank = Choices.Collect(player, territoryId, rank)
  local rewards = handler:ProgressionPointsToRewards(entries, territoryId, player)
  -- The shipped conversion gives only the house card while the first house is still to take.
  if #rewards == #entries then
    for index, reward in ipairs(rewards) do
      if blank[index] then
        reward.value = ""
      end
    end
  end
  return rewards
end

-- Whether the rank's own list (the bonuses the client itself sends a 4040 for) holds the bonus of
-- category `key`.
local function rankOffers(player, territoryId, key)
  local shipped = ProgressionPointRequestBus.Event.GetAvailableProgressionPointsData(
    player, crc(territoryId), true)
  for i = 1, #shipped do
    if category(player, shipped[i].id) == key then
      return true
    end
  end
  return false
end

-- The bonus name of reward `rewardId` when the rank does not offer it, else nil.
function Choices.OffRankBonus(player, territoryId, rewardId)
  local key = category(player, rewardId)
  if key == nil or rankOffers(player, territoryId, key) then
    return nil
  end
  for _, name in ipairs(BONUSES) do
    if category(player, crc(name)) == key then
      return name
    end
  end
  return nil
end

-- TerritoryDataHandler:RedeemTerritoryReward(territoryId, rewardId, callbackSelf, callbackFn)
-- sends RequestSpendTerritoryStandingPoint, which the client drops for a bonus its rank table
-- does not offer (live 2026-12-13: nothing reached the sim). Such a pick goes as the hidden line
-- "!territorypoint <territory> <bonus>" instead (bins/sim/src/world/territory_choices.rs), and
-- the callback hears true as the shipped function tells it. Every other pick is the shipped one.
function Choices.WrapRedeem(handler, player)
  Choices.player = player
  if handler.ProjectNPRedeem ~= nil or handler.RedeemTerritoryReward == nil then
    return
  end
  local shipped = handler.RedeemTerritoryReward
  handler.ProjectNPRedeem = shipped
  handler.RedeemTerritoryReward = function(self, territoryId, rewardId, callbackSelf, callbackFn)
    local ok, name = pcall(Choices.OffRankBonus, Choices.player, territoryId, rewardId)
    if not ok or name == nil then
      return shipped(self, territoryId, rewardId, callbackSelf, callbackFn)
    end
    Channel.Send("!territorypoint " .. tostring(territoryId) .. " " .. name)
    if callbackFn ~= nil then
      pcall(callbackFn, callbackSelf, true)
    end
  end
end

-- The rank's own bonuses, as the shipped function took them.
local function rankBonuses(popup, handler)
  return handler:GetRedeemableTerritoryRewards(popup.territoryId)
end

local function show(popup, handler, rewards)
  popup.rewardsData = rewards

  local current = {}
  local held = handler:GetCurrentTerritoryRewards(popup.territoryId)
  for i = 1, #held do
    current[held[i].stat] = held[i].value
  end

  local nameKey, last = updateTexts(popup, handler)
  popup.lastSlide = last

  if ensureCards(popup, #rewards) then
    Channel.Later(Choices, CLONE_WAIT, function()
      if popup.rewardsData == rewards then
        present(popup, nameKey, current)
      end
    end)
  else
    present(popup, nameKey, current)
  end
end

-- The patched UpdateAvailableRewards: every bonus; the rank's own ones should that fail.
function Choices.UpdateAvailableRewards(popup, handler)
  pcall(function()
    Choices.WrapRedeem(handler, popup.dataLayer:GetDataFromNode(PLAYER_PATH))
  end)
  local ok = pcall(function()
    show(popup, handler, everyBonus(popup, handler))
  end)
  if not ok then
    show(popup, handler, rankBonuses(popup, handler))
  end
end

return Choices
