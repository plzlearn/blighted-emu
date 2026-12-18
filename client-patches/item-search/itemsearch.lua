-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Item search: the search box of the inventory and of storage, with OR, regular expressions
-- and comparisons (client-patches/item-search, README.md there).
--
-- The shipped InventoryFilter (lyshineui/inventory/inventoryfilter.luac) keeps its object;
-- three of its functions call this module instead of their own body:
--   ParseFilterText(self, text)  -> Search.Parse(self, text): self.npQuery, the compiled query
--   IsInFilter(self, itemDef)    -> self.npQuery:Match(itemDef, ItemCommon)
--   IsClear(self)                -> self.npQuery == nil
--
-- Every form the shipped search knew still works (words, -word, +word, [perk], -[perk], t5,
-- 600). See README.md for the whole syntax.

local Search = {}

-- Steps one regular expression may take on one name before it counts as no match.
local BUDGET = 20000

-- ---------------------------------------------------------------------------------------------
-- Regular expressions: a small backtracking engine. Lua 5.1 has only Lua patterns, which have
-- no alternation and no groups. Matching is case-insensitive (the text is lower case, and so are
-- the pattern's letters) and works on bytes.
-- ---------------------------------------------------------------------------------------------

local Regex = {}
Search.Regex = Regex

local byte, sub, lower, find = string.byte, string.sub, string.lower, string.find

local function classTest(letter)
  local set = ({ d = "%d", w = "[%w_]", s = "%s" })[lower(letter)]
  if set == nil then return nil end
  local negate = letter ~= lower(letter)
  return function(b)
    local hit = find(string.char(b), set) ~= nil
    if negate then return not hit end
    return hit
  end
end

-- Parser: pattern text -> tree of nodes.
local Parser = {}
Parser.__index = Parser

function Parser:peek(offset)
  local at = self.pos + (offset or 0)
  return sub(self.text, at, at)
end

function Parser:fail(message)
  error({ regex = message }, 0)
end

function Parser:alternation()
  local options = { self:sequence() }
  while self:peek() == "|" do
    self.pos = self.pos + 1
    options[#options + 1] = self:sequence()
  end
  if #options == 1 then return options[1] end
  return { kind = "alt", options = options }
end

function Parser:sequence()
  local items = {}
  while true do
    local c = self:peek()
    if c == "" or c == "|" or c == ")" then break end
    local atom = self:atom()
    items[#items + 1] = self:quantified(atom)
  end
  return { kind = "seq", items = items }
end

-- The number at the parser's position, or nil (position unchanged).
function Parser:number()
  local digits = string.match(self.text, "^%d+", self.pos)
  if digits == nil then return nil end
  self.pos = self.pos + #digits
  return tonumber(digits)
end

function Parser:quantified(atom)
  local c = self:peek()
  local min, max
  if c == "*" then
    min, max = 0, math.huge
    self.pos = self.pos + 1
  elseif c == "+" then
    min, max = 1, math.huge
    self.pos = self.pos + 1
  elseif c == "?" then
    min, max = 0, 1
    self.pos = self.pos + 1
  elseif c == "{" then
    local start = self.pos
    self.pos = self.pos + 1
    min = self:number()
    if min ~= nil then
      max = min
      if self:peek() == "," then
        self.pos = self.pos + 1
        max = self:number() or math.huge
      end
    end
    if min == nil or self:peek() ~= "}" or max < min then
      -- Not a repeat count: a literal "{".
      self.pos = start
      return atom
    end
    self.pos = self.pos + 1
  else
    return atom
  end
  local lazy = false
  if self:peek() == "?" then
    lazy = true
    self.pos = self.pos + 1
  end
  if atom.kind == "bol" or atom.kind == "eol" then self:fail("nothing to repeat") end
  return { kind = "rep", node = atom, min = min, max = max, lazy = lazy }
end

function Parser:atom()
  local c = self:peek()
  self.pos = self.pos + 1
  if c == "(" then
    if self:peek() == "?" and self:peek(1) == ":" then self.pos = self.pos + 2 end
    local inner = self:alternation()
    if self:peek() ~= ")" then self:fail("missing )") end
    self.pos = self.pos + 1
    return inner
  elseif c == "[" then
    return self:class()
  elseif c == "." then
    return { kind = "any" }
  elseif c == "^" then
    return { kind = "bol" }
  elseif c == "$" then
    return { kind = "eol" }
  elseif c == "\\" then
    local e = self:peek()
    if e == "" then self:fail("trailing \\") end
    self.pos = self.pos + 1
    local test = classTest(e)
    if test then return { kind = "class", test = test } end
    return { kind = "char", b = byte(lower(e)) }
  elseif c == "*" or c == "+" or c == "?" then
    self:fail("nothing to repeat")
  end
  return { kind = "char", b = byte(lower(c)) }
end

function Parser:class()
  local negate = false
  if self:peek() == "^" then
    negate = true
    self.pos = self.pos + 1
  end
  local ranges, tests = {}, {}
  local first = true
  while true do
    local c = self:peek()
    if c == "" then self:fail("missing ]") end
    if c == "]" and not first then
      self.pos = self.pos + 1
      break
    end
    first = false
    self.pos = self.pos + 1
    local lo
    if c == "\\" then
      local e = self:peek()
      if e == "" then self:fail("missing ]") end
      self.pos = self.pos + 1
      local test = classTest(e)
      if test then
        tests[#tests + 1] = test
      else
        lo = byte(lower(e))
      end
    else
      lo = byte(lower(c))
    end
    if lo then
      local hi = lo
      if self:peek() == "-" and self:peek(1) ~= "]" and self:peek(1) ~= "" then
        local h = self:peek(1)
        self.pos = self.pos + 2
        if h == "\\" then
          h = self:peek()
          self.pos = self.pos + 1
        end
        hi = byte(lower(h))
        if hi < lo then self:fail("bad range") end
      end
      ranges[#ranges + 1] = { lo, hi }
    end
  end
  return {
    kind = "class",
    test = function(b)
      local hit = false
      for _, r in ipairs(ranges) do
        if b >= r[1] and b <= r[2] then
          hit = true
          break
        end
      end
      if not hit then
        for _, t in ipairs(tests) do
          if t(b) then
            hit = true
            break
          end
        end
      end
      if negate then return not hit end
      return hit
    end,
  }
end

-- Compiler: node -> function(s, i, k), which matches at byte i and calls k(next) for each way
-- it can end, until k returns true. `state.steps` counts the work against BUDGET.
local function compile(node, state)
  local kind = node.kind
  if kind == "char" then
    local b = node.b
    return function(s, i, k)
      if byte(s, i) == b then return k(i + 1) end
      return false
    end
  elseif kind == "any" then
    return function(s, i, k)
      if i <= #s then return k(i + 1) end
      return false
    end
  elseif kind == "class" then
    local test = node.test
    return function(s, i, k)
      local b = byte(s, i)
      if b and test(b) then return k(i + 1) end
      return false
    end
  elseif kind == "bol" then
    return function(s, i, k)
      if i == 1 then return k(i) end
      return false
    end
  elseif kind == "eol" then
    return function(s, i, k)
      if i == #s + 1 then return k(i) end
      return false
    end
  elseif kind == "seq" then
    local parts = {}
    for index, item in ipairs(node.items) do parts[index] = compile(item, state) end
    local function chain(index)
      if index > #parts then
        return function(_, i, k) return k(i) end
      end
      local first, rest = parts[index], chain(index + 1)
      return function(s, i, k)
        return first(s, i, function(j) return rest(s, j, k) end)
      end
    end
    return chain(1)
  elseif kind == "alt" then
    local options = {}
    for index, option in ipairs(node.options) do options[index] = compile(option, state) end
    return function(s, i, k)
      for _, option in ipairs(options) do
        if option(s, i, k) then return true end
      end
      return false
    end
  elseif kind == "rep" then
    local inner, min, max, lazy = compile(node.node, state), node.min, node.max, node.lazy
    return function(s, i, k)
      local function try(count, at)
        state.steps = state.steps + 1
        if state.steps > BUDGET then error({ budget = true }, 0) end
        local function more()
          if count >= max then return false end
          return inner(s, at, function(j)
            -- A repeat that matched nothing would loop forever.
            if j == at and count >= min then return false end
            return try(count + 1, j)
          end)
        end
        if lazy then
          if count >= min and k(at) then return true end
          return more()
        end
        if more() then return true end
        return count >= min and k(at)
      end
      return try(0, i)
    end
  end
  error("unknown node " .. tostring(kind))
end

-- The compiled expression of `pattern`, or nil and why not.
function Regex.Compile(pattern)
  local parser = setmetatable({ text = pattern, pos = 1 }, Parser)
  local ok, tree = pcall(function()
    local root = parser:alternation()
    if parser.pos <= #pattern then parser:fail("unmatched )") end
    return root
  end)
  if not ok then
    if type(tree) == "table" and tree.regex then return nil, tree.regex end
    error(tree, 0)
  end
  local state = { steps = 0 }
  local run = compile(tree, state)
  local accept = function() return true end
  return {
    -- Whether the expression matches anywhere in `text`.
    Test = function(text)
      state.steps = 0
      local ok2, hit = pcall(function()
        for start = 1, #text + 1 do
          if run(text, start, accept) then return true end
        end
        return false
      end)
      if ok2 then return hit end
      if type(hit) == "table" and hit.budget then return false end
      error(hit, 0)
    end,
  }
end

-- ---------------------------------------------------------------------------------------------
-- Queries: the search box's text -> groups of terms. Groups are joined by "|" (any group may
-- match); the terms of a group must all match.
-- ---------------------------------------------------------------------------------------------

local RARITY = { common = 0, uncommon = 1, rare = 2, epic = 3, legendary = 4, artifact = 5 }
Search.RARITY = RARITY

local FIELDS = {
  gs = "gearScore", gearscore = "gearScore",
  t = "tier", tier = "tier",
  r = "rarity", rarity = "rarity",
}

local COMPARE = {
  ["<"] = function(a, b) return a < b end,
  ["<="] = function(a, b) return a <= b end,
  [">"] = function(a, b) return a > b end,
  [">="] = function(a, b) return a >= b end,
  ["="] = function(a, b) return a == b end,
  [":"] = function(a, b) return a == b end,
}

local function trim(text)
  return (string.gsub(text, "^%s*(.-)%s*$", "%1"))
end

-- The text from `pos` up to the unescaped `close`, and the position after it (or after the
-- end when there is none: the player is still typing it).
local function until_close(text, pos, close, escapes)
  local out = {}
  while pos <= #text do
    local c = sub(text, pos, pos)
    if escapes and c == "\\" and sub(text, pos + 1, pos + 1) == close then
      out[#out + 1] = close
      pos = pos + 2
    elseif escapes and c == "\\" then
      out[#out + 1] = sub(text, pos, pos + 1)
      pos = pos + 2
    elseif c == close then
      return table.concat(out), pos + 1
    else
      out[#out + 1] = c
      pos = pos + 1
    end
  end
  return table.concat(out), pos
end

-- A term from a plain word (no quotes, brackets or slashes), or nil when it is no term.
local function wordTerm(word)
  -- The help tooltip shows <= and >= as the font's ≤ and ≥ (it cannot show < or >), so those
  -- work too.
  word = (string.gsub(string.gsub(word, "\226\137\164", "<="), "\226\137\165", ">="))
  local name, op, value = string.match(word, "^(%a+)([<>]=?)(.+)$")
  if name == nil then
    name, op, value = string.match(word, "^(%a+)([=:])(.+)$")
  end
  local field = name and FIELDS[name]
  -- "gs>" without its number yet: left out until it has one.
  local bare = string.match(word, "^(%a+)[<>=:]=?$")
  if bare and FIELDS[bare] then return nil end
  if field then
    local number = tonumber(value)
    if number == nil and field == "rarity" then number = RARITY[value] end
    if number == nil then return nil end
    return { kind = "compare", field = field, test = COMPARE[op], value = number }
  end
  local tier = string.match(word, "^t(%d+)$")
  if tier then
    return { kind = "compare", field = "tier", test = COMPARE[">="], value = tonumber(tier) }
  end
  local number = tonumber(word)
  if number and number >= 0 then
    return { kind = "compare", field = "gearScore", test = COMPARE[">="], value = number }
  end
  return { kind = "name", text = word }
end

-- A term of the text inside "[...]".
local function perkTerm(inside)
  inside = trim(inside)
  if #inside >= 2 and sub(inside, 1, 1) == "/" then
    local pattern = until_close(inside, 2, "/", true)
    local regex = Regex.Compile(pattern)
    if regex == nil or pattern == "" then return nil end
    return { kind = "perkRegex", regex = regex }
  end
  if inside == "" then return nil end
  return { kind = "perk", text = lower(inside) }
end

-- The groups of `text`, each a list of terms. Terms that cannot be read yet (a regular
-- expression half typed, "gs>" without a number) are left out, as the shipped search did.
function Search.ParseText(text)
  local groups, terms = {}, {}
  local pos = 1
  local function endGroup()
    if #terms > 0 then groups[#groups + 1] = terms end
    terms = {}
  end
  while pos <= #text do
    local c = sub(text, pos, pos)
    if c == " " or c == "\t" then
      pos = pos + 1
    elseif c == "|" then
      endGroup()
      pos = pos + 1
    else
      local negate = false
      if c == "-" or c == "+" then
        negate = c == "-"
        pos = pos + 1
        c = sub(text, pos, pos)
      end
      local term
      if c == "\"" then
        local phrase
        phrase, pos = until_close(text, pos + 1, "\"", false)
        if phrase ~= "" then term = { kind = "name", text = lower(phrase) } end
      elseif c == "[" then
        local inside
        inside, pos = until_close(text, pos + 1, "]", false)
        term = perkTerm(inside)
      elseif c == "/" then
        local pattern
        pattern, pos = until_close(text, pos + 1, "/", true)
        local regex = pattern ~= "" and Regex.Compile(pattern)
        if regex then term = { kind = "regex", regex = regex } end
      else
        local word = string.match(text, "^[^ \t|]*", pos)
        pos = pos + #word
        if word ~= "" then term = wordTerm(lower(word)) end
      end
      if term then
        term.negate = negate
        terms[#terms + 1] = term
      end
    end
  end
  endGroup()
  return groups
end

-- ---------------------------------------------------------------------------------------------
-- Items
-- ---------------------------------------------------------------------------------------------

local function localize(text)
  return LyShineScriptBindRequestBus.Broadcast.LocalizeText(text)
end

-- Fills the item's searchable fields once, as the shipped IsInFilter did (the same field names,
-- so the shipped code's caching keeps working), plus its rarity level.
function Search.Prepare(itemDef, itemCommon)
  if itemDef.hasBeenProcessedByFilter then return end
  local descriptor = itemDef.itemDescriptor
  if itemDef.displayName then
    itemDef.displayName = lower(itemDef.displayName)
  else
    itemDef.displayName = lower(localize(descriptor:GetItemDisplayName()) or "")
  end
  if not itemDef.gearScore then itemDef.gearScore = descriptor:GetGearScore() end
  local perks
  if itemDef.perkDisplayNames ~= nil then
    perks = table.concat(itemDef.perkDisplayNames, " ")
  else
    perks = localize(table.concat(itemCommon:GetPerkDisplayNames(descriptor), " "))
  end
  itemDef.perkDisplayNamesConcat = lower(perks or "")
  local rarity = 0
  pcall(function()
    if descriptor:UsesRarity() then rarity = descriptor:GetRarityLevel() or 0 end
  end)
  itemDef.npRarity = rarity
  itemDef.hasBeenProcessedByFilter = true
end

local function field(itemDef, name)
  if name == "rarity" then return itemDef.npRarity or 0 end
  return itemDef[name] or 0
end

local function termMatches(term, itemDef)
  local kind = term.kind
  if kind == "name" then
    return find(itemDef.displayName, term.text, 1, true) ~= nil
  elseif kind == "perk" then
    return find(itemDef.perkDisplayNamesConcat, term.text, 1, true) ~= nil
  elseif kind == "regex" then
    return term.regex.Test(itemDef.displayName)
  elseif kind == "perkRegex" then
    return term.regex.Test(itemDef.perkDisplayNamesConcat)
  elseif kind == "compare" then
    return term.test(field(itemDef, term.field), term.value)
  end
  return true
end

-- Whether the item matches the query's groups (each item already prepared).
function Search.Matches(groups, itemDef)
  for _, terms in ipairs(groups) do
    local all = true
    for _, term in ipairs(terms) do
      if termMatches(term, itemDef) == term.negate then
        all = false
        break
      end
    end
    if all then return true end
  end
  return false
end

local Query = {}
Query.__index = Query

-- IsInFilter(self, itemDef), with self.npQuery as self.
function Query:Match(itemDef, itemCommon)
  Search.Prepare(itemDef, itemCommon)
  return Search.Matches(self.groups, itemDef)
end

-- ParseFilterText(self, text). Clears the shipped fields too (Reset), so nothing still reads an
-- older search from them. The patched function raises the filter's version after.
function Search.Parse(filter, text)
  filter.npQuery = nil
  pcall(filter.Reset, filter)
  if type(text) ~= "string" then return end
  local groups = Search.ParseText(text)
  if #groups > 0 then filter.npQuery = setmetatable({ groups = groups }, Query) end
end

return Search
