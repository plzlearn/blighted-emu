-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Tests of itemsearch.lua with the game's buses stubbed. Run from the repository root:
--   lua5.1 client-patches/item-search/itemsearch_test.lua
-- (not shipped: the mod ships only itemsearch.lua).

local here = arg[0]:match("^(.*)/[^/]*$") or "."

-- LocalizeText turns "@key" into its text; other text stays.
local TEXT = {
  ["@iron_ingot"] = "Iron Ingot",
  ["@perk_keen"] = "Keen",
  ["@perk_vicious"] = "Vicious",
}
LyShineScriptBindRequestBus = {
  Broadcast = {
    LocalizeText = function(text)
      return (string.gsub(text, "@[%w_]+", function(key) return TEXT[key] or key end))
    end,
  },
}

function RequireScript() error("not in tests") end

local Search = dofile(here .. "/itemsearch.lua")

local failures, count = 0, 0
local function check(name, got, want)
  count = count + 1
  if got ~= want then
    failures = failures + 1
    print(("FAIL %s: got %s, want %s"):format(name, tostring(got), tostring(want)))
  end
end

-- Regular expressions --------------------------------------------------------------------------

local function re(pattern, text)
  local regex, err = Search.Regex.Compile(pattern)
  if regex == nil then return "error: " .. err end
  return regex.Test(text)
end

check("literal", re("ingot", "iron ingot"), true)
check("literal miss", re("ingot", "iron ore"), false)
check("case", re("IRON", "iron ingot"), true)
check("alternation", re("ore|ingot", "iron ingot"), true)
check("alternation miss", re("ore|plank", "iron ingot"), false)
check("group", re("^(iron|steel) ingot$", "steel ingot"), true)
check("group anchored", re("^(iron|steel) ingot$", "orichalcum ingot"), false)
check("non-capturing", re("(?:a|b)c", "xbc"), true)
check("dot star", re("^i.*t$", "iron ingot"), true)
check("plus", re("^a+b$", "aaab"), true)
check("plus none", re("^a+b$", "b"), false)
check("optional", re("^colou?r$", "color"), true)
check("count", re("^a{2,3}$", "aaa"), true)
check("count over", re("^a{2,3}$", "aaaa"), false)
check("count exact", re("^a{2}$", "aa"), true)
check("count open", re("^a{2,}$", "aaaaa"), true)
check("literal brace", re("a{x", "a{x"), true)
check("lazy", re("^a+?b", "aab"), true)
check("class", re("^t[1-5]$", "t4"), true)
check("class miss", re("^t[1-3]$", "t4"), false)
check("negated class", re("^[^aeiou]+$", "rhythm"), true)
check("digit", re("\\d\\d\\d", "gs 600"), true)
check("not digit", re("^\\D+$", "gs 600"), false)
check("word", re("^\\w+$", "iron_ingot"), true)
check("space", re("iron\\singot", "iron ingot"), true)
check("escaped dot", re("a\\.b", "axb"), false)
check("escaped dot hit", re("a\\.b", "a.b"), true)
check("eol", re("ingot$", "iron ingot"), true)
check("bol", re("^ingot", "iron ingot"), false)
check("empty repeat", re("^(a*)*b$", "aab"), true)
check("unclosed group", re("(ab", "ab"), "error: missing )")
check("unclosed class", re("[ab", "ab"), "error: missing ]")
check("stray )", re("ab)", "ab"), "error: unmatched )")
check("nothing to repeat", re("*a", "a"), "error: nothing to repeat")
-- A catastrophic pattern ends at the budget as no match rather than hanging.
check("budget", re("^(a+)+$", string.rep("a", 30) .. "b"), false)

-- Items -------------------------------------------------------------------------------------------

local function descriptor(name, gearScore, rarity, perks)
  return {
    name = name, perks = perks or {},
    GetItemDisplayName = function() return name end,
    GetGearScore = function() return gearScore end,
    UsesRarity = function() return rarity ~= nil end,
    GetRarityLevel = function() return rarity end,
  }
end

local ItemCommon = {
  GetPerkDisplayNames = function(_, d) return d.perks end,
}

local function item(name, tier, gearScore, rarity, perks)
  return { itemDescriptor = descriptor(name, gearScore, rarity, perks), tier = tier }
end

local ITEMS = {
  ingot = item("@iron_ingot", 2, 0),
  ore = item("Iron Ore", 1, 0),
  steel = item("Steel Ingot", 3, 0),
  sword = item("Orichalcum Sword", 5, 625, 3, { "@perk_keen", "@perk_vicious" }),
  axe = item("Starmetal Axe", 4, 540, 2, { "@perk_keen" }),
  hat = item("Fishing Hat", 5, 600, 4, { "Luck" }),
}

-- A fresh filter as the shipped InventoryFilter has it, then the patched functions.
local function filter()
  return {
    version = 0,
    resets = 0,
    Reset = function(self) self.resets = self.resets + 1 end,
  }
end

local function hits(text)
  local f = filter()
  Search.Parse(f, text)
  if f.npQuery == nil then return "clear" end
  local names = {}
  for _, key in ipairs({ "ingot", "ore", "steel", "sword", "axe", "hat" }) do
    local def = ITEMS[key]
    def.hasBeenProcessedByFilter = false
    def.displayName = nil
    def.gearScore = nil
    if f.npQuery:Match(def, ItemCommon) then names[#names + 1] = key end
  end
  return table.concat(names, " ")
end

check("empty", hits(""), "clear")
check("spaces", hits("   "), "clear")
check("nil", hits(nil), "clear")
check("word", hits("ingot"), "ingot steel")
check("localized name", hits("iron ingot"), "ingot")
check("and", hits("iron ingot"), "ingot")
check("case", hits("IRON"), "ingot ore")
check("exclude", hits("iron -ore"), "ingot")
check("plus", hits("+iron"), "ingot ore")
check("phrase", hits("\"n ing\""), "ingot")
check("phrase unclosed", hits("\"n ing"), "ingot")
check("or", hits("ore | steel"), "ore steel")
check("or no spaces", hits("ore|steel"), "ore steel")
check("or groups", hits("iron ingot | axe"), "ingot axe")
check("empty group", hits("| ore"), "ore")
check("regex", hits("/^(iron|steel) ingot$/"), "ingot steel")
check("regex with space", hits("/iron ore/"), "ore")
check("regex negated", hits("ingot -/^steel/"), "ingot")
check("regex unclosed", hits("/ingot$"), "ingot steel")
check("regex half typed", hits("/(ingot"), "clear")
check("regex half typed with word", hits("iron /(ingot"), "ingot ore")
check("perk", hits("[keen]"), "sword axe")
check("perk localized", hits("[vicious]"), "sword")
check("perk excluded", hits("-[vicious] [keen]"), "axe")
check("perk regex", hits("[/vic|luck/]"), "sword hat")
check("perk unclosed", hits("[kee"), "sword axe")
check("tier compat", hits("t4"), "sword axe hat")
check("gs compat", hits("600"), "sword hat")
check("gs compare", hits("gs<600 gs>0"), "axe")
check("gs equal", hits("gs=600"), "hat")
check("gearscore name", hits("gearscore>=600"), "sword hat")
check("tier compare", hits("tier<=2"), "ingot ore")
check("tier colon", hits("t:3"), "steel")
check("tooltip less-equal", hits("tier\226\137\1642"), "ingot ore")
check("tooltip greater-equal", hits("gearscore\226\137\165600"), "sword hat")
check("tooltip rarity", hits("r\226\137\165rare"), "sword axe hat")
check("rarity number", hits("r>=3"), "sword hat")
check("rarity name", hits("rarity=epic"), "sword")
check("rarity name compare", hits("r>=rare"), "sword axe hat")
check("rarity none", hits("r=common"), "ingot ore steel")
check("half comparison", hits("gs>"), "clear")
check("bad rarity", hits("r=shiny"), "clear")
check("not a field", hits("a<b"), "")
check("exclude number", hits("-600"), "ingot ore steel axe")
check("lone dash", hits("-"), "clear")
check("complex", hits("t5 [keen] | /hat$/ r=legendary"), "sword hat")

-- The filter object.
do
  local f = filter()
  Search.Parse(f, "ingot")
  check("reset called", f.resets, 1)
  check("query set", f.npQuery ~= nil, true)
  Search.Parse(f, "")
  check("query cleared", f.npQuery, nil)
end

-- Fields are cached on the item def, as the shipped filter does.
do
  local def = item("@iron_ingot", 2, 0)
  Search.Prepare(def, ItemCommon)
  check("display name", def.displayName, "iron ingot")
  check("processed", def.hasBeenProcessedByFilter, true)
  def.itemDescriptor = nil
  Search.Prepare(def, ItemCommon) -- would fail if it read the descriptor again
  check("cached", def.displayName, "iron ingot")
end

-- An item without rarity, and a descriptor whose rarity call fails.
do
  local def = item("Broken", 1, 0)
  def.itemDescriptor.UsesRarity = function() error("no") end
  Search.Prepare(def, ItemCommon)
  check("rarity fallback", def.npRarity, 0)
end

print(("%d checks, %d failed"):format(count, failures))
if failures > 0 then os.exit(1) end
