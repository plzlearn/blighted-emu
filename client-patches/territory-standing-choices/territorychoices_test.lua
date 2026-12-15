-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Tests of territorychoices.lua with the game's buses stubbed. Run from the repository root:
--   lua5.1 client-patches/territory-standing-choices/territorychoices_test.lua
-- (not shipped: the mod ships only territorychoices.lua).

local here = arg[0]:match("^(.*)/[^/]*$") or "."

local BONUSES = {
  "TB_GainStorage", "TB_GainGatherRate", "TB_GainStanding", "TB_GainXP", "TB_GainFactionRep",
  "TB_GainHousePoints", "TB_TaxStations", "TB_TaxTradingPost", "TB_TaxProperty",
  "TB_PurchaseHouse",
}
local CATEGORY = {}
for index, name in ipairs(BONUSES) do
  CATEGORY[name] = index
end

-- A fresh object per call, as a Crc32 userdata: two of the same name are not equal.
Math = {
  CreateCrc32 = function(text)
    return { name = text }
  end,
}

-- One test world: the shipped entries of the rank, and how GetUiProgressionPointData behaves.
local world = {}

ProgressionPointRequestBus = {
  Event = {
    GetStaticProgressionPointData = function(_, id)
      local index = CATEGORY[id.name]
      if index == nil then
        return nil
      end
      return {
        territoryBonusCategory = index,
        requiredProgressionLevel = id.name == "TB_PurchaseHouse" and 1 or 0,
      }
    end,
    GetAvailableProgressionPointsData = function()
      return world.shipped
    end,
    GetUiProgressionPointData = function(player, a, b, flag)
      return world.ui(player, a, b, flag)
    end,
  },
}

-- The hidden channel: the lines sent.
local sent = {}
RequireScript = function()
  return {
    Later = function(_, _, fn) fn() end,
    Send = function(line) table.insert(sent, line) end,
  }
end

local Choices = dofile(here .. "/territorychoices.lua")

local failures = 0
local function check(condition, what)
  if not condition then
    failures = failures + 1
    print("FAIL: " .. what)
  end
end

local function entry(name, value, can)
  return { id = Math.CreateCrc32(name), upgradeValue = value, canUpgrade = can }
end

local function names(entries)
  local list = {}
  for _, e in ipairs(entries) do
    table.insert(list, e.id.name)
  end
  return table.concat(list, ",")
end

local function find(entries, name)
  for index, e in ipairs(entries) do
    if e.id.name == name then
      return e, index
    end
  end
  return nil
end

-- Rank 0 lists standing, XP, gathering and the house; GetUiProgressionPointData fails.
world.shipped = {
  entry("TB_GainStanding", 0.02, true),
  entry("TB_GainXP", 0.03, true),
  entry("TB_GainGatherRate", 0.01, true),
  entry("TB_PurchaseHouse", 0, false),
}
world.ui = function()
  error("no such call")
end
local entries, blank = Choices.Collect("player", "2", 0)
check(#entries == 10, "rank 0 offers all 10 bonuses: " .. names(entries))
check(entries[1].id.name == "TB_GainStorage", "storage comes first")
local standing, standingAt = find(entries, "TB_GainStanding")
check(standing.upgradeValue == 0.02 and not blank[standingAt], "a listed bonus keeps its value")
local storage, storageAt = find(entries, "TB_GainStorage")
check(storage.canUpgrade and blank[storageAt], "an unlisted bonus is offered without a value")
local house, houseAt = find(entries, "TB_PurchaseHouse")
check(house ~= nil and not house.canUpgrade and not blank[houseAt],
  "the house needs rank 1: shown greyed")

-- Rank 5 with the house bought: the house entry cannot take a point, so it is left out.
world.shipped = {
  entry("TB_TaxStations", 0.01, true),
  entry("TB_TaxTradingPost", 0.01, true),
  entry("TB_GainStorage", 50, true),
  entry("TB_PurchaseHouse", 0, false),
}
entries = Choices.Collect("player", "2", 5)
check(#entries == 9 and find(entries, "TB_PurchaseHouse") == nil,
  "a bought house is left out: " .. names(entries))

-- A GetUiProgressionPointData whose answers match the shipped entries (point, territory order)
-- gives the values of the other bonuses; one at its most points is left out.
local function loadFresh()
  return dofile(here .. "/territorychoices.lua")
end
Choices = loadFresh()
local values = {
  TB_GainStorage = { 50, true }, TB_GainGatherRate = { 0.01, true },
  TB_GainStanding = { 0.02, true }, TB_GainXP = { 0.03, true },
  TB_GainFactionRep = { 0.02, false }, TB_GainHousePoints = { 1, true },
  TB_TaxStations = { 0.01, true }, TB_TaxTradingPost = { 0.01, true },
  TB_TaxProperty = { 0.01, true }, TB_PurchaseHouse = { 0, false },
}
world.shipped = {
  entry("TB_GainStanding", 0.02, true),
  entry("TB_GainXP", 0.03, true),
  entry("TB_GainGatherRate", 0.01, true),
  entry("TB_PurchaseHouse", 0, false),
}
world.ui = function(_, a, b)
  -- The real order is (point, territory): the other order answers a default entry.
  if CATEGORY[a.name] == nil then
    return { id = Math.CreateCrc32("Invalid"), upgradeValue = 0, canUpgrade = false }
  end
  local v = values[a.name]
  return { id = Math.CreateCrc32(a.name), upgradeValue = v[1], canUpgrade = v[2] }
end
entries, blank = Choices.Collect("player", "2", 5)
check(find(entries, "TB_GainFactionRep") == nil, "a bonus at its most points is left out")
storage, storageAt = find(entries, "TB_GainStorage")
check(storage ~= nil and storage.upgradeValue == 50 and not blank[storageAt],
  "the probe gives an unlisted bonus its value")
check(#entries == 8, "8 bonuses left (faction reputation capped, house bought): " .. names(entries))

-- A probe that answers values unlike the shipped entries is never used.
Choices = loadFresh()
world.ui = function(_, a)
  return { id = Math.CreateCrc32(a.name), upgradeValue = 999, canUpgrade = false }
end
entries, blank = Choices.Collect("player", "2", 5)
storage, storageAt = find(entries, "TB_GainStorage")
check(storage ~= nil and storage.canUpgrade and blank[storageAt],
  "a probe that disagrees with the shipped entries is ignored")

-- Rows and layout.
local function same(list, wanted)
  return table.concat(list, ",") == table.concat(wanted, ",")
end
check(same(Choices.Rows(4), { 4 }), "4 cards: one row")
check(same(Choices.Rows(5), { 5 }), "5 cards: one row")
check(same(Choices.Rows(9), { 5, 4 }), "9 cards: 5 and 4")
check(same(Choices.Rows(10), { 5, 5 }), "10 cards: 5 and 5")
check(same(Choices.Rows(6), { 3, 3 }), "6 cards: 3 and 3")

local spots, scale = Choices.Layout(4, 1820, 525, 326, 484)
check(scale == 1, "4 cards keep their size")
check(spots[1].y == 262.5 and spots[4].y == 262.5, "one row in the middle")
check(math.abs((spots[1].x + spots[4].x) / 2 - 910) < 1e-9, "the row is centered")
check(math.abs(spots[2].x - spots[1].x - 356) < 1e-9, "cards 30 apart, as shipped")

spots, scale = Choices.Layout(10, 1820, 525, 326, 484)
check(math.abs(scale - (525 + 120) / (2 * 484 + 30)) < 1e-9, "two rows fit the taller area")
check(spots[1].y == 242, "two rows start at the top")
check(math.abs(spots[6].y - spots[1].y - (484 + 30)) < 1e-9, "rows a card and a gap apart")

-- Picks: a bonus the rank offers goes the shipped way; any other as the hidden line.
world.shipped = {
  entry("TB_GainStanding", 0.02, true),
  entry("TB_GainXP", 0.03, true),
  entry("TB_GainGatherRate", 0.01, true),
}
local shippedCalls = {}
local handler = {
  RedeemTerritoryReward = function(_, territoryId, rewardId)
    table.insert(shippedCalls, tostring(territoryId) .. " " .. rewardId.name)
  end,
}
Choices.WrapRedeem(handler, "player")
Choices.WrapRedeem(handler, "player")
local heard = {}
local popup = { OnRedeemResult = function(self, result) table.insert(heard, result) end }
handler:RedeemTerritoryReward(2, Math.CreateCrc32("TB_GainXP"), popup, popup.OnRedeemResult)
handler:RedeemTerritoryReward(2, Math.CreateCrc32("TB_GainStorage"), popup, popup.OnRedeemResult)
check(table.concat(shippedCalls, ",") == "2 TB_GainXP", "an offered bonus is the shipped call")
check(#sent == 1 and sent[1] == "!territorypoint 2 TB_GainStorage",
  "another bonus is the hidden line: " .. table.concat(sent, ","))
check(#heard == 1 and heard[1] == true, "the popup hears the hidden pick went")
handler:RedeemTerritoryReward(2, Math.CreateCrc32("TB_Unknown"), popup, popup.OnRedeemResult)
check(#shippedCalls == 2, "an unknown reward is the shipped call")

if failures > 0 then
  print(failures .. " failed")
  os.exit(1)
end
print("territorychoices: all passed")
