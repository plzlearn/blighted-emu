-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Project NP: the live shop (client-patches/live-shop, README.md there). A faction shop's screen
-- (the old world guild shop, lyshineui/oldworldguilds/owguildshop.luac) shows a stock the sim
-- chooses (bins/sim/src/world/live_shop.rs) in place of its own list, and buys through lines to
-- the sim (the native extension's channel, else hidden chat) instead of the game's purchase call.
--
-- One hook calls this module (make_liveshop_toml.py): OwGuildShop:UpdatePrices() ->
-- LiveShop.UpdatingPrices(screen) first. The screen keeps each faction's list in
-- screen.guildShops[guildCRC] ({ availableItems, ranks, rankToRankInfo }), made once by
-- PopulateGuildShops; the live stock replaces availableItems there, all in the first rank.
local Channel = RequireScript("LyShineUI.ProjectNP.Shared.HiddenChannel")

local LiveShop = {}

local PREFIX = "[LiveShop] "
-- The conversion ids of our listings start with this; the game's never do.
local ID_PREFIX = "ProjectNPLive_"
-- Seconds without an answer to a buy before the screen takes purchases again.
local BUY_TIMEOUT = 8
-- A shop of the design files has its small icon under this path (shop_icon_small of its file): our
-- own shop, whose base shop's list is never right for it.
local OWN_ICON = "lyshineui/projectnp/"

-- shop key (the guild CRC or the shop id, as text) -> false (the shop's own list) or
-- { week = n, slots = { ... } }.
LiveShop.stocks = {}
LiveShop.screen = nil
LiveShop.guild = nil
-- Which screen is open: "guild" (the faction shop) or "shop" (the general shop screen), and the
-- shop key sent to the sim.
LiveShop.kind = nil
LiveShop.key = nil
-- Whether the open general shop is one of our own (OWN_ICON).
LiveShop.own = false
LiveShop.watching = false
-- The purchase the sim has not answered yet: { id = <conversion id>, at = <clock> }, else nil.
LiveShop.buying = nil
LiveShop.reopening = false
LiveShop.pricing = false

-- A trace saved to ProjectNPLiveShopLog_<account>.json next to the settings
-- (%APPDATA%/AGS/New World/savedata), while the mod is new: the game's log drops Debug.Log.
local TRACE_FILE = "ProjectNPLiveShopLog"
local TRACE_MAX = 60
local traced = {}

local function Log(text)
  if #traced >= TRACE_MAX then return end
  local t = 0
  pcall(function() t = os.clock() end)
  local line = string.gsub(string.format("%.2f %s", t, tostring(text)), '[%c\\"]', " ")
  table.insert(traced, '"' .. line .. '"')
  pcall(function()
    OptionsDataBus.Broadcast.SaveJson('{"log":[' .. table.concat(traced, ",") .. "]}", TRACE_FILE)
  end)
end

Log("loaded")

-- `text` cut at each `separator` (one plain character), empty parts kept.
local function Split(text, separator)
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

local function Words(text)
  local words = {}
  for word in string.gmatch(text, "%S+") do
    table.insert(words, word)
  end
  return words
end

local itemManager = nil
local function Items()
  if itemManager == nil then
    pcall(function() itemManager = RequireScript("LyShineUI._Common.StaticItemDataManager") end)
  end
  return itemManager
end

-- The item id (CRC-32) and static data the client knows `name` by: the exact text's or the
-- lower-case text's, whichever the static item data has.
local itemIds = {}
local function ItemId(name)
  if itemIds[name] ~= nil then return itemIds[name] end
  local manager = Items()
  local candidates = { Math.CreateCrc32(name), Math.CreateCrc32(string.lower(name)) }
  for _, id in ipairs(candidates) do
    local found = false
    pcall(function() found = manager ~= nil and manager:GetItem(id) ~= nil end)
    if found then
      itemIds[name] = id
      return id
    end
  end
  Log("no item data for " .. name)
  itemIds[name] = candidates[1]
  return candidates[1]
end

-- The perk id (CRC-32) and static data the client knows perk `name` by, as ItemId.
local perkIds = {}
local function PerkId(name)
  if perkIds[name] ~= nil then return perkIds[name] end
  local candidates = { Math.CreateCrc32(name), Math.CreateCrc32(string.lower(name)) }
  for _, id in ipairs(candidates) do
    local found = false
    pcall(function() found = ItemDataManagerBus.Broadcast.GetStaticPerkData(id).id == id end)
    if found then
      perkIds[name] = id
      return id
    end
  end
  Log("no perk data for " .. name)
  perkIds[name] = candidates[1]
  return candidates[1]
end

-- Gives `descriptor` the perks `perks` (perk ids), which its item card lists. SetPerks takes the
-- game's own vector only (as itemcommon.luac GetFullDescriptorFromId makes it): it accepts a Lua
-- table without an error and sets nothing. The item a purchase gives has the perks whatever this
-- does; the first listing logs how it went.
local perksLogged = false
local function SetPerks(descriptor, perks)
  if perks == nil or #perks == 0 then return end
  local count = -1
  local ok, problem = pcall(function()
    local vector = vector_Crc32()
    for _, name in ipairs(perks) do vector:push_back(PerkId(name)) end
    descriptor:SetPerks(vector)
    count = descriptor:GetPerkCount()
  end)
  if not perksLogged then
    perksLogged = true
    Log("perks: " .. tostring(ok) .. " " .. tostring(count) .. " of " .. #perks .. " " .. tostring(problem))
  end
end

local itemCommon = nil
-- The attribute line of perk `id` (data `perk`) on item `itemId` at `gearScore`, as the item
-- card writes it (dynamictooltip_itemstats.luac); nil for a perk that gives no attributes.
local function AttributeText(player, id, perk, itemId, gearScore)
  if itemCommon == nil then itemCommon = RequireScript("LyShineUI._Common.ItemCommon") end
  local found, placing = {}, 0
  for _, attribute in ipairs(itemCommon.AttributeDisplayOrder) do
    local bus = CharacterAttributeRequestBus.Event
    local amount = bus.GetAttributeBonus(player, id, attribute.stat, itemId, gearScore, false) or 0
    if amount ~= 0 then table.insert(found, { amount = amount, name = attribute.name }) end
    placing = placing + (bus.GetAttributeBonus(player, id, attribute.stat, itemId, gearScore, true) or 0)
  end
  if #found == 0 and placing == 0 then return nil end
  table.sort(found, function(a, b) return a.amount > b.amount end)
  local values = { total = placing }
  if placing > 0 then values.amount1 = placing end
  for at, entry in ipairs(found) do
    values["amount" .. at] = entry.amount
    values["attribute" .. at] = entry.name
  end
  return GetLocalizedReplacementText(perk.statDisplayText, values)
end

-- `text` without its markup: the purchase screen's description shows plain text.
local function Plain(text)
  return (string.gsub(tostring(text or ""), "<[^>]+>", ""))
end

-- One line per perk of the rolled item of `slot`, its name and what it does, under its gear
-- score: the purchase screen's description.
local function PerkText(screen, slot)
  local itemId = ItemId(slot.item)
  local lines = {}
  if slot.gearScore ~= nil then
    table.insert(lines, "Gear score " .. slot.gearScore .. (slot.bound and ", bound to you when bought" or ""))
  end
  for _, name in ipairs(slot.perks) do
    local id = PerkId(name)
    local title, effect = name, ""
    local ok, problem = pcall(function()
      local perk = ItemDataManagerBus.Broadcast.GetStaticPerkData(id)
      title = Plain(LyShineScriptBindRequestBus.Broadcast.LocalizeText(perk.displayName))
      local player = screen.playerEntityId
      local attributes = nil
      local read, why = pcall(function() attributes = AttributeText(player, id, perk, itemId, slot.gearScore) end)
      if not read then Log("attributes: " .. tostring(why)) end
      effect = Plain(attributes or perk:GetLocalizedDescription(itemId, slot.gearScore, player))
    end)
    if not ok then Log("perk text: " .. tostring(problem)) end
    if title ~= "" and effect ~= "" then
      table.insert(lines, title .. ": " .. effect)
    elseif title .. effect ~= "" then
      table.insert(lines, title .. effect)
    end
  end
  return table.concat(lines, "\n\n")
end

-- The guild shop's listing for slot `slot` of `stock`, as PopulateGuildShops makes them.
local function Listing(stock, slot)
  local descriptor = ItemDescriptor()
  descriptor.itemId = ItemId(slot.item)
  descriptor.quantity = slot.quantity
  pcall(function()
    local data = Items():GetItem(descriptor.itemId)
    if data ~= nil then
      if data.gearScoreOverride ~= nil and data.gearScoreOverride > 0 then
        descriptor.gearScore = data.gearScoreOverride
      else
        descriptor.gearScore = data.baseGearScore
      end
    end
  end)
  if slot.gearScore ~= nil then descriptor.gearScore = slot.gearScore end
  SetPerks(descriptor, slot.perks)
  return {
    conversionID = ID_PREFIX .. stock.week .. "_" .. slot.slot,
    itemDescriptor = descriptor,
    influence = 0,
    coin = slot.coins,
    rank = 0,
    order = slot.slot,
    azothPrice = 0,
    itemPriceId = 0,
    itemPrice = 0,
    entitlementId = "",
    storeCooldown = 0,
    liveSlot = slot.slot,
    liveWeek = stock.week,
  }
end

-- Puts the live stock (or, without one, the shop's own list back) into the screen's list of
-- guild `guild`. Whether the list changed.
local function Apply(screen, guild)
  local shop = screen.guildShops and screen.guildShops[guild]
  if shop == nil then return false end
  if shop.liveShipped == nil then
    local counts = {}
    for _, info in ipairs(shop.ranks or {}) do counts[info.rank] = info.numAvailableItems end
    shop.liveShipped = { items = shop.availableItems, counts = counts }
  end
  local stock = LiveShop.stocks[tostring(guild)]
  if stock then
    local items = {}
    for _, slot in ipairs(stock.slots) do table.insert(items, Listing(stock, slot)) end
    shop.availableItems = items
    for _, info in ipairs(shop.ranks or {}) do
      info.numAvailableItems = info.rank == 0 and #items or 0
    end
    shop.liveWeek = stock.week
  elseif shop.liveWeek ~= nil then
    shop.availableItems = shop.liveShipped.items
    for _, info in ipairs(shop.ranks or {}) do
      info.numAvailableItems = shop.liveShipped.counts[info.rank] or 0
    end
    shop.liveWeek = nil
  else
    return false
  end
  return true
end

-- Two stocks list the same slots.
local function Same(a, b)
  if not a or not b then return a == b end
  if a.week ~= b.week or #a.slots ~= #b.slots then return false end
  for at, slot in ipairs(a.slots) do
    local other = b.slots[at]
    if slot.slot ~= other.slot or slot.item ~= other.item or slot.quantity ~= other.quantity or slot.coins ~= other.coins
      or slot.gearScore ~= other.gearScore or slot.perkText ~= other.perkText then
      return false
    end
  end
  return true
end

-- The time point `seconds` from now; nil when the game's clock types are missing.
local function Later(seconds)
  local point = nil
  pcall(function() point = WallClockTimePoint:Now():AddDuration(Duration.FromSecondsUnrounded(seconds)) end)
  return point
end

-- The open stock's slot `number` of week `week`; nil when gone.
local function SlotAt(week, number)
  local stock = LiveShop.key ~= nil and LiveShop.stocks[LiveShop.key]
  if not stock or stock.week ~= week then return nil end
  for _, slot in ipairs(stock.slots) do
    if slot.slot == number then return slot end
  end
  return nil
end

-- Whether a limit of `slot` waits for a time point: timed, daily and weekly items.
local function Waits(slot)
  return slot.limit == "t" or slot.limit == "d" or slot.limit == "w"
end

-- Whether this player may buy `slot` now: not a once item it bought, not a timed, daily or
-- weekly item waiting.
local function Available(slot)
  if slot.wait < 0 then return false end
  if Waits(slot) and slot.untilPoint ~= nil then
    local waiting = false
    pcall(function() waiting = WallClockTimePoint:Now() < slot.untilPoint end)
    return not waiting
  end
  return true
end

-- "[LiveShop] <serial> list <live> <shop> <week>|<slot>,<item>,<quantity>,<coins>,<limit>,<wait>,<cooldown>|..."
-- limit: r (repeatable), t (timed), d (daily), w (weekly), o (once); wait: seconds until this
-- player may buy it, -1 for never (a once item it bought); cooldown: a timed item's seconds
-- between purchases, a daily or weekly item's seconds until its reset. A rolled item adds
-- ",<gear score>,<bound>,<perk>;<perk>...": the week's item, its perks by perk id.
local function OnList(words, parts)
  local shop = words[5]
  if shop == nil then return end
  local stock = false
  if words[4] == "1" then
    stock = { week = tonumber(words[6]) or 0, slots = {} }
    for at = 2, #parts do
      local fields = Split(parts[at], ",")
      local slot, item, quantity, coins = tonumber(fields[1]), fields[2], tonumber(fields[3]), tonumber(fields[4])
      if slot ~= nil and item ~= nil and item ~= "" and quantity ~= nil and coins ~= nil then
        local entry = {
          slot = slot, item = item, quantity = quantity, coins = coins,
          limit = fields[5] or "r", wait = tonumber(fields[6]) or 0, cooldown = tonumber(fields[7]) or 0,
          gearScore = tonumber(fields[8] or ""), bound = fields[9] == "1",
          perks = (fields[10] ~= nil and fields[10] ~= "") and Split(fields[10], ";") or nil,
          perkText = fields[10] or "",
        }
        if entry.wait > 0 then entry.untilPoint = Later(entry.wait) end
        table.insert(stock.slots, entry)
      end
    end
  end
  local before = LiveShop.stocks[shop]
  LiveShop.stocks[shop] = stock
  local screen, guild = LiveShop.screen, LiveShop.guild
  if screen == nil or LiveShop.key ~= shop then return end
  if Same(before, stock) then
    -- The same items; their limits may have changed (a purchase): the listings ask for them
    -- again (GetShopListingData, wrapped by WrapConversions).
    if stock and LiveShop.kind == "shop" then
      local ok, problem = pcall(screen.UpdateShopItemsAndWallet, screen)
      if not ok then Log("limits: " .. tostring(problem)) end
    end
    return
  end
  if LiveShop.kind == "shop" then
    -- A game's own shop without a live stock already shows its list.
    if not stock and before == nil and not LiveShop.own then return end
    -- OpenShop lays out the listings again; ShopCommon.GetShopItemConversions (wrapped by
    -- WrapConversions) hands it the new stock.
    -- As CloseShop does first: OpenShop connects the screen's buses and data observers (the
    -- coin amount among them) and cannot connect them twice. The listings shown so far are the
    -- shop's own; the wallet update updates every one of them by its conversion id, which the
    -- new list lacks, and stops at the first: forget them (the list shows its new ones again).
    pcall(screen.DisconnectBusesAndDataNodes, screen)
    screen.shopItemsByConversionId = {}
    LiveShop.reopening = true
    local ok, problem = pcall(screen.OpenShop, screen, LiveShop.shopId)
    LiveShop.reopening = false
    if not ok then Log("reopen: " .. tostring(problem)) end
    return
  end
  do
    -- The screen shows this guild: open it again on the new list (OpenGuildShop lays out the
    -- ranks and the item list from screen.guildShops).
    local ok, problem = pcall(function()
      if Apply(screen, guild) and screen.currentShop ~= nil then
        LiveShop.reopening = true
        screen:OpenGuildShop(guild)
      end
    end)
    LiveShop.reopening = false
    if not ok then Log("show: " .. tostring(problem)) end
  end
end

-- "[LiveShop] <serial> buy <ok> <week> <slot> <count>|<text>"
-- Sends nothing back: two chat lines this close together trip the client's chat limit ("Sending
-- too many messages"). A limited item's new state follows from the purchase itself.
local function OnBuy(words, parts)
  local pending = LiveShop.buying
  LiveShop.buying = nil
  if pending ~= nil then pcall(function() Log(string.format("bought in %.2f s", os.clock() - pending.at)) end) end
  local screen = LiveShop.screen
  if words[4] ~= "1" then
    Channel.Notify(parts[2] ~= "" and parts[2] or "The purchase failed.")
    LiveShop.PurchaseOver(pending, false)
    return
  end
  if screen == nil then return end
  local week, slot, count = tonumber(words[5]), tonumber(words[6]), tonumber(words[7]) or 1
  local bought = SlotAt(week, slot)
  if bought ~= nil and bought.limit == "o" then
    bought.wait = -1
  elseif bought ~= nil and Waits(bought) and bought.cooldown > 0 then
    bought.wait = bought.cooldown
    bought.untilPoint = Later(bought.cooldown)
  end
  local listing = nil
  pcall(function()
    local items = LiveShop.kind == "shop" and screen.itemConversionsByConversionId or screen.currentShop.availableItems
    for _, item in pairs(items) do
      if item.liveWeek == week and item.liveSlot == slot then listing = item end
    end
  end)
  LiveShop.PurchaseOver(pending, true)
  if listing == nil then return end
  if LiveShop.kind == "shop" then
    -- The wallet and the listings' affordability follow the coins the sim took. The answer can
    -- come before the client's coin amount changes, so update again a moment later.
    pcall(screen.UpdateShopItemsAndWallet, screen)
    for _, seconds in ipairs({ 0.5, 1.5, 3 }) do
      Channel.Later({}, seconds, function()
        if LiveShop.screen ~= screen then return end
        local ok, problem = pcall(screen.UpdateShopItemsAndWallet, screen)
        if not ok then Log("wallet: " .. tostring(problem)) end
      end)
    end
  end
  pcall(function()
    local name = listing.itemDescriptor:GetDisplayName()
    if count == 1 then
      screen:ShowBanner(LyShineScriptBindRequestBus.Broadcast.LocalizeTextWithReplacement("@owg_single_item_purchased", name))
    else
      screen:ShowBanner(GetLocalizedReplacementText("@owg_multiple_items_purchased", { itemName = name, amount = count }))
    end
  end)
end

function LiveShop.OnLine(line)
  Log("answer: " .. string.sub(line, 1, 120))
  local parts = Split(string.sub(line, string.len(PREFIX) + 1), "|")
  local words = Words(parts[1] or "")
  if words[2] == "list" then
    OnList({ "", words[1], words[2], words[3], words[4], words[5] }, parts)
  elseif words[2] == "buy" then
    OnBuy({ "", words[1], words[2], words[3], words[4], words[5], words[6] }, parts)
  end
end

-- Whether the shop screen the module last saw is open: a faction shop's element is enabled
-- while it shows (CloseGuildShop disables it); the general shop screen closes through its
-- OnTransitionOut (ShopClosing).
local function ShopOpen()
  local screen = LiveShop.screen
  if screen == nil then return false end
  if LiveShop.kind == "guild" then
    local enabled = false
    pcall(function() enabled = UiElementBus.Event.IsEnabled(screen.entityId) end)
    return enabled == true
  end
  return LiveShop.shopOpen == true
end

-- The sim pushed the live shop's state topic (bins/sim/src/world/extension.rs): a stock turned
-- over at a reset, or a game master's !liveshop push. An open shop asks for its stock again; its
-- answer shows the new one (OnList). A closed shop asks when it next opens anyway.
function LiveShop.OnState(value)
  local open = ShopOpen()
  Log("state pushed " .. tostring(value) .. (open and ", asking again" or ", shop not open"))
  if not open or LiveShop.buying or LiveShop.key == nil then return end
  Channel.SendDirect("!liveshop list " .. LiveShop.key)
end

-- Starts reading the sim's answers and state pushes, once.
local function StartWatching(screen)
  if LiveShop.watching then return end
  local ok, problem = pcall(Channel.Watch, screen, LiveShop, PREFIX, LiveShop.OnLine)
  LiveShop.watching = ok
  if not ok then Log("watch: " .. tostring(problem)) return end
  ok, problem = pcall(Channel.WatchState, "liveshop", LiveShop.OnState)
  if not ok then Log("watch state: " .. tostring(problem)) end
end

-- The general shop screen is closing.
function LiveShop.ShopClosing(screen, ...)
  LiveShop.shopOpen = false
  return LiveShop.closingShipped(screen, ...)
end

-- The purchase line of `count` of slot `slot` of period `week`, naming the open shop, so the
-- sim buys from that shop's stock (each shop of the design files has its own).
local function BuyLine(week, slot, count)
  local line = "!liveshop buy "
  if LiveShop.key ~= nil then line = line .. LiveShop.key .. " " end
  return line .. week .. " " .. slot .. " " .. tostring(count or 1)
end

-- The purchase of the listing `id` goes to the sim: no other starts before its answer, or
-- BUY_TIMEOUT seconds without one.
local function StartBuying(id, line)
  local pending = { id = id, at = 0 }
  pcall(function() pending.at = os.clock() end)
  LiveShop.buying = pending
  Channel.Later({}, BUY_TIMEOUT, function()
    if LiveShop.buying ~= pending then return end
    LiveShop.buying = nil
    Log("no answer to a purchase")
    Channel.Notify("The shop did not answer. Check your inventory before you try again.")
    LiveShop.PurchaseOver(pending, false)
  end)
  Channel.SendDirect(line)
end

-- The screen's purchase: ours through the sim, the game's for every other listing.
function LiveShop.Purchase(screen, itemData, quantity)
  if itemData == nil or itemData.liveSlot == nil then
    return LiveShop.shipped(screen, itemData, quantity)
  end
  if LiveShop.buying then return end
  StartBuying(itemData.conversionID, BuyLine(itemData.liveWeek, itemData.liveSlot, quantity))
end

-- OwGuildShop:UpdatePrices() is starting. OpenGuildShop calls it once it has chosen the guild's
-- list (screen.currentShop): watch the answers, take over the purchase, put a stock already
-- known in the list, ask the sim for the stock (its answer opens the shop again when the stock
-- changed). The update asks the game for each listing's price by its conversion id: with the
-- live stock shown, this prices the game's own listings only and returns true, and the hook
-- skips the shipped update.
function LiveShop.UpdatingPrices(screen)
  if LiveShop.pricing then return false end
  local guild = screen.guildCRC
  LiveShop.screen = screen
  LiveShop.guild = guild
  LiveShop.kind = "guild"
  LiveShop.key = tostring(guild)
  if not LiveShop.reopening then
    Log("opening " .. type(guild) .. " " .. tostring(guild))
    StartWatching(screen)
    if screen.OnPurchaseConfirmed ~= LiveShop.Purchase then
      LiveShop.shipped = screen.OnPurchaseConfirmed
      screen.OnPurchaseConfirmed = LiveShop.Purchase
    end
    Channel.SendDirect("!liveshop list " .. tostring(guild))
  end
  local ok, problem = pcall(Apply, screen, guild)
  if not ok then Log("apply: " .. tostring(problem)) end
  local shop = screen.currentShop
  if shop == nil or shop.liveWeek == nil then return false end
  local live = shop.availableItems
  shop.availableItems = shop.liveShipped.items
  LiveShop.pricing = true
  ok, problem = pcall(screen.UpdatePrices, screen)
  LiveShop.pricing = false
  shop.availableItems = live
  if not ok then Log("prices: " .. tostring(problem)) end
  return true
end

-- The general shop screen (lyshineui/shop/shop.luac), opened by NPCs such as the Catacombs
-- vendor. Its OpenShop gets the listings from ShopCommon.GetShopItemConversions (plain tables
-- made from the price table's rows, coin price and all); the module wraps that function, so the
-- screen lays out and prices the live stock as it would its own.

-- The general shop's row for slot `slot` of `stock`, with every field GetShopItemConversions
-- copies from the price table (shopcommon.luac).
local function ShopRow(stock, slot, shopData)
  local row = Listing(stock, slot)
  local progression = shopData.progressionId
  return {
    conversionID = row.conversionID,
    categoricalProgressionId = progression,
    entitlementId = "",
    itemDescriptor = row.itemDescriptor,
    conversionName = row.conversionID,
    playerQuantity = 0,
    displayOrder = slot.slot,
    rankCheckCategoricalProgressionId = progression,
    requiredRank = 0,
    currencyPrice = slot.coins,
    azothCurrencyPrice = 0,
    progressionPrice = 0,
    itemPriceId = 0,
    itemPrice = 0,
    progression2Id = 0,
    progression2Cost = 0,
    progression3Id = 0,
    progression3Cost = 0,
    primaryClass = "",
    canBeBought = true,
    canBeSold = false,
    canBeBoughtAndSold = false,
    showInContracts = false,
    storeCooldownDuration = 0,
    liveSlot = slot.slot,
    liveWeek = stock.week,
  }
end

-- The general shop's view models give a coin cost the icon "/lyshineui/images/icon_crown",
-- which the client does not find (retail shops on this screen never charge coins); the game's
-- coin icon is this one.
local BROKEN_COIN_ICON = "/lyshineui/images/icon_crown"
local COIN_ICON = "lyshineui/images/icons/misc/icon_coin.dds"
-- The general shop's one rank while it shows the live stock: its tab and the listings' heading.
local STOCK_LABEL = "Wares"

-- Puts the coin icon in place of the broken one in the Lua tables of `value`, `depth` deep.
local function FixCoinIcons(value, depth, seen)
  if type(value) ~= "table" or depth <= 0 or seen[value] then return end
  seen[value] = true
  for key, field in pairs(value) do
    if field == BROKEN_COIN_ICON then
      value[key] = COIN_ICON
    elseif type(field) == "table" then
      FixCoinIcons(field, depth - 1, seen)
    end
  end
end

local viewModels = nil
-- Wraps every function of ShopViewModels once, so the view models they make carry the coin icon.
local function WrapViewModels()
  if viewModels ~= nil then return end
  viewModels = RequireScript("LyShineUI.Shop.ShopViewModels")
  for name, shipped in pairs(viewModels) do
    if type(shipped) == "function" then
      viewModels[name] = function(...)
        local results = { shipped(...) }
        for _, result in ipairs(results) do pcall(FixCoinIcons, result, 4, {}) end
        return unpack(results)
      end
    end
  end
end

-- The open stock's slot that `conversion` (a row of ShopRow) lists; nil when gone.
local function SlotOf(conversion)
  return SlotAt(conversion.liveWeek, conversion.liveSlot)
end

-- Puts the limit of the slot `conversion` lists into `data`, a listing's data
-- (ShopCommon.GetShopListingData), which the listing and its detail panel show: one at a time;
-- a once item this player bought is owned (the list row hides its price and shows its unlocked
-- label); a timed item shows its cooldown, running (red, counting down) or not (yellow). Never
-- isLocked: a locked row (shopgriditem.luac) hides its cooldown and shows a rank's lock icon.
local function ApplyLimit(data, conversion)
  local slot = SlotOf(conversion)
  if slot == nil or slot.limit == "r" then return end
  data.maxAffordable = math.min(data.maxAffordable or 1, 1)
  if slot.wait < 0 then
    data.isOwned = true
  elseif Waits(slot) then
    data.hasCooldown = true
    data.cooldownDuration = slot.cooldown
    if not Available(slot) then
      data.isCoolingDown = true
      data.cooldownEndTime = slot.untilPoint
    end
  end
end

-- Whether the open shop waits for its stock: one of our own that the sim has not answered for.
-- It shows an empty list until then, not its base shop's.
local function Waiting()
  return LiveShop.kind == "shop" and LiveShop.own and LiveShop.key ~= nil and LiveShop.stocks[LiveShop.key] == nil
end

local common = nil
-- Wraps ShopCommon.GetShopItemConversions once: for the open shop with a live stock, the rows
-- of that stock; for every other call, the shipped function's. Wraps GetShopListingData too, so
-- a live listing shows its limit.
local function WrapConversions()
  if common ~= nil then return end
  common = RequireScript("LyShineUI.Shop.ShopCommon")
  local shippedListing = common.GetShopListingData
  common.GetShopListingData = function(conversion, player, inventory, costs)
    local data = shippedListing(conversion, player, inventory, costs)
    if data ~= nil and conversion ~= nil and conversion.liveSlot ~= nil then
      local ok, problem = pcall(ApplyLimit, data, conversion)
      if not ok then Log("limit: " .. tostring(problem)) end
    end
    return data
  end
  local shipped = common.GetShopItemConversions
  common.GetShopItemConversions = function(shopData, player, conversionEntity)
    local stock = LiveShop.kind == "shop" and LiveShop.key ~= nil and LiveShop.stocks[LiveShop.key]
    local mine = false
    pcall(function() mine = shopData.progressionId == LiveShop.shopProgression end)
    if stock and mine then
      local ok, rows = pcall(function()
        local rows = {}
        for _, slot in ipairs(stock.slots) do table.insert(rows, ShopRow(stock, slot, shopData)) end
        return rows
      end)
      if ok then return rows end
      Log("rows: " .. tostring(rows))
    end
    if mine and Waiting() then return {} end
    return shipped(shopData, player, conversionEntity)
  end
  -- The rank list and the heading over the listings name the shop progression's ranks (the
  -- Catacombs shop's "Catacombs Delver"). With the live stock shown, one rank of ours instead.
  local shippedRanks = common.GetShopRankInfoByRank
  common.GetShopRankInfoByRank = function(shopData, conversions, player)
    local stock = LiveShop.kind == "shop" and LiveShop.key ~= nil and LiveShop.stocks[LiveShop.key]
    local mine = false
    pcall(function() mine = shopData.progressionId == LiveShop.shopProgression end)
    if mine and (stock or Waiting()) then
      return {{
        rank = 0,
        listingCount = stock and #stock.slots or 0,
        isLocked = false,
        requiredProgressForRank = 0,
        maximumProgressForRank = 0,
        requiredCoinForRank = 0,
        requiredPlayerLevelForRank = 0,
        azothCost = 0,
        displayName = STOCK_LABEL,
      }}
    end
    return shippedRanks(shopData, conversions, player)
  end
end

-- The shop key the sim knows `shopId` by: the id itself, or a number as text. A shop id is a
-- CRC-32, often above 2^31, which "%d" clamps (this client's Lua); "%.0f" writes it whole.
local function ShopKey(shopId)
  if type(shopId) == "number" then return string.format("%.0f", shopId) end
  return tostring(shopId)
end

-- The general shop's purchase: ours through the sim, the game's for every other listing. The
-- detail panel calls it as screen:OnPurchaseConfirmed(conversionId, quantity).
function LiveShop.ShopPurchase(screen, conversionId, quantity)
  local row = nil
  pcall(function() row = screen.itemConversionsByConversionId[conversionId] end)
  if row == nil or row.liveSlot == nil then
    return LiveShop.shopShipped(screen, conversionId, quantity)
  end
  local slot = SlotOf(row)
  if slot ~= nil and not Available(slot) then return end
  if LiveShop.buying then return end
  StartBuying(conversionId, BuyLine(row.liveWeek, row.liveSlot, quantity))
end

-- Why the player cannot buy `slot` now, for the detail panel's line above its button.
local function Reason(slot)
  if slot.wait < 0 then return "You already bought this." end
  if slot.limit == "d" then return "Available again after the daily reset." end
  if slot.limit == "w" then return "Available again after the weekly reset." end
  return "Available again when the cooldown ends."
end

-- The live listing the detail panel `panel` shows (a row of ShopRow); nil for the game's own.
local function PanelRow(panel)
  local row = nil
  pcall(function() row = LiveShop.screen.itemConversionsByConversionId[panel.shopItemData.conversionId] end)
  if row == nil or row.liveSlot == nil then return nil end
  return row
end

-- The detail panel's buy button (shopitemdetailpanel.luac UpdateConfirmButton, called on each
-- Refresh): the shipped update grays it out for an owned or cooling-down listing, without a
-- reason; a live listing this player cannot buy now gets its reason in the panel's red line
-- (SetButtonDisabledText, where "Insufficient funds" shows). While a purchase waits for the
-- sim's answer the button says so and takes no press.
function LiveShop.ConfirmButton(panel)
  LiveShop.confirmShipped(panel)
  local ok, problem = pcall(function()
    local row = PanelRow(panel)
    if row == nil then return end
    if LiveShop.buying ~= nil then
      panel.ConfirmButton:SetEnabled(false)
      panel.ConfirmButton:SetText("Purchasing...")
      return
    end
    local slot = SlotOf(row)
    if slot == nil or Available(slot) then return end
    panel.ConfirmButton:SetEnabled(false)
    panel:SetButtonDisabledText(Reason(slot), true)
  end)
  if not ok then Log("confirm: " .. tostring(problem)) end
end

-- The player confirmed the purchase (OnConfirmUnlock). The shipped panel buys and closes at
-- once; for a live listing it stays open until the sim answers (PurchaseOver).
function LiveShop.ConfirmUnlock(panel)
  if PanelRow(panel) == nil then return LiveShop.unlockShipped(panel) end
  if LiveShop.buying ~= nil then return end
  local ok, problem = pcall(panel.callback, panel.context, panel.shopItemData.conversionId, panel.quantity)
  if not ok then Log("buy: " .. tostring(problem)) end
  pcall(panel.UpdateConfirmButton, panel)
end

-- The purchase `pending` is over: the detail panel that still shows its listing closes when it
-- was bought, else takes purchases again.
function LiveShop.PurchaseOver(pending, bought)
  if LiveShop.kind ~= "shop" or LiveShop.screen == nil then return end
  local ok, problem = pcall(function()
    local panel = LiveShop.screen.ShopItemDetailPanel
    if not panel:IsOpen() then return end
    if bought and pending ~= nil and panel.shopItemData.conversionId == pending.id then
      panel:OnClose()
    else
      panel:UpdateConfirmButton()
    end
  end)
  if not ok then Log("purchase over: " .. tostring(problem)) end
end

-- The detail panel's description (SetDescription): a rolled listing's gear score and perks, so
-- the player reads exactly what the purchase gives; every other listing's own text.
function LiveShop.Description(panel, text, isPlain)
  local row = PanelRow(panel)
  local slot = row ~= nil and SlotOf(row) or nil
  if slot ~= nil and slot.perks ~= nil then
    local ok, perks = pcall(PerkText, LiveShop.screen, slot)
    if ok and perks ~= "" then return LiveShop.descriptionShipped(panel, perks, true) end
    if not ok then Log("description: " .. tostring(perks)) end
  end
  return LiveShop.descriptionShipped(panel, text, isPlain)
end

-- The screen's header and progress panel. With the live stock shown, the shop's progression
-- panel (its standing and ranks, "Upgrade available") says nothing about our listings: hidden.
function LiveShop.ShopVisuals(screen)
  LiveShop.shopVisualsShipped(screen)
  if LiveShop.kind == "shop" and LiveShop.key ~= nil and LiveShop.stocks[LiveShop.key] then
    pcall(function() UiElementBus.Event.SetIsEnabled(screen.Properties.ProgressPanel, false) end)
  end
end

-- Shop:OpenShop(shopId) is starting: watch the answers, take over the purchase, wrap the
-- listings, ask the sim for the stock (its answer opens the shop again when the stock changed).
function LiveShop.OpeningShop(screen, shopId)
  LiveShop.screen = screen
  LiveShop.kind = "shop"
  LiveShop.shopId = shopId
  LiveShop.key = ShopKey(shopId)
  pcall(function()
    LiveShop.shopProgression = ShopDataManagerRequestBus.Broadcast.GetShopData(shopId).progressionId
  end)
  local icon = ""
  pcall(function()
    icon = string.lower(tostring(ShopDataManagerRequestBus.Broadcast.GetShopData(shopId).shopIconSmall or ""))
  end)
  LiveShop.own = string.find(string.gsub(icon, "\\", "/"), OWN_ICON, 1, true) ~= nil
  LiveShop.shopOpen = true
  if LiveShop.reopening then return end
  if type(screen.OnTransitionOut) == "function" and screen.OnTransitionOut ~= LiveShop.ShopClosing then
    LiveShop.closingShipped = screen.OnTransitionOut
    screen.OnTransitionOut = LiveShop.ShopClosing
  end
  pcall(function()
    local panel = screen.ShopItemDetailPanel
    if panel.UpdateConfirmButton ~= LiveShop.ConfirmButton then
      LiveShop.confirmShipped = panel.UpdateConfirmButton
      panel.UpdateConfirmButton = LiveShop.ConfirmButton
    end
    if panel.OnConfirmUnlock ~= LiveShop.ConfirmUnlock then
      LiveShop.unlockShipped = panel.OnConfirmUnlock
      panel.OnConfirmUnlock = LiveShop.ConfirmUnlock
    end
    if panel.SetDescription ~= LiveShop.Description then
      LiveShop.descriptionShipped = panel.SetDescription
      panel.SetDescription = LiveShop.Description
    end
  end)
  Log("opening shop " .. type(shopId) .. " " .. LiveShop.key .. " progression " .. tostring(LiveShop.shopProgression)
    .. (LiveShop.own and " ours" or " icon " .. icon))
  local ok, problem = pcall(WrapConversions)
  if not ok then Log("wrap: " .. tostring(problem)) end
  ok, problem = pcall(WrapViewModels)
  if not ok then Log("view models: " .. tostring(problem)) end
  if screen.UpdateShopScreenVisuals ~= LiveShop.ShopVisuals then
    LiveShop.shopVisualsShipped = screen.UpdateShopScreenVisuals
    screen.UpdateShopScreenVisuals = LiveShop.ShopVisuals
  end
  StartWatching(screen)
  if screen.OnPurchaseConfirmed ~= LiveShop.ShopPurchase then
    LiveShop.shopShipped = screen.OnPurchaseConfirmed
    screen.OnPurchaseConfirmed = LiveShop.ShopPurchase
  end
  Channel.SendDirect("!liveshop list " .. LiveShop.key)
end

return LiveShop
