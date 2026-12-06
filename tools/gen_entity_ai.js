const fs = require('fs');
const path = require('path');

const compiledPath = process.argv[2];
const entitiesDir = process.argv[3];
const outPath = process.argv[4];
const compiled = fs.readFileSync(compiledPath, 'utf8').trim().split('\n').filter(Boolean).map(JSON.parse);

const ROOT = path.dirname(entitiesDir);

function walk(dir) {
  let out = [];
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) out = out.concat(walk(p));
    else if (e.name.endsWith('.json')) out.push(p);
  }
  return out;
}

function parseSource(file) {
  const text = fs.readFileSync(file, 'utf8');
  try {
    const obj = eval('(' + text + ')');
    return { file, obj };
  } catch (err) {
    console.error('skip unparsable', file, err.message);
    return null;
  }
}

function isObject(value) {
  return value && typeof value === 'object' && !Array.isArray(value);
}

// Vintage Story entity inheritance patches objects and replaces arrays.
function mergeObjects(base, override) {
  if (!isObject(base)) return override;
  if (!isObject(override)) return override === undefined ? base : override;
  const out = { ...base };
  for (const [key, value] of Object.entries(override)) {
    if (isObject(value) && isObject(out[key])) out[key] = mergeObjects(out[key], value);
    else out[key] = value;
  }
  return out;
}

const sourceCache = new Map();
const loading = new Set();

function loadSourceFile(file) {
  if (sourceCache.has(file)) return sourceCache.get(file);
  if (loading.has(file)) throw new Error('cyclic inheritFrom at ' + file);
  loading.add(file);
  const parsed = parseSource(file);
  if (!parsed) return null;
  let obj = parsed.obj;
  if (obj && obj.inheritFrom) {
    const parentPath = path.join(ROOT, String(obj.inheritFrom) + '.json');
    const parent = loadSourceFile(parentPath);
    if (!parent) throw new Error('missing parent ' + parentPath + ' for ' + file);
    obj = mergeObjects(parent, obj);
  }
  loading.delete(file);
  sourceCache.set(file, obj);
  return obj;
}

function variantStates(group) {
  const states = group.states || [];
  return states.map((state) => typeof state === 'string' ? state : state.code).filter(Boolean);
}

function expandCodes(obj) {
  const groups = obj.variantgroups || [];
  if (groups.length === 0) return [obj.code];
  const skip = (obj.skipvariants || obj.skipVariants || []).map((p) => wildcardRegex(p));
  let codes = [obj.code];
  for (const group of groups) {
    const states = variantStates(group);
    if (states.length === 0) return [];
    const next = [];
    for (const code of codes) for (const state of states) next.push(code + '-' + state);
    codes = next;
  }
  return codes.filter((code) => !skip.some((re) => re.test(code)));
}

function wildcardRegex(pattern) {
  const escaped = pattern.split('*').map((part) => part.replace(/[.+?^${}()|[\]\\]/g, '\\$&')).join('.*');
  return new RegExp('^' + escaped + '$');
}

function patternScore(pattern, code) {
  if (!pattern.includes('*')) return pattern === code ? 100000 + pattern.length : -1;
  if (!wildcardRegex(pattern).test(code)) return -1;
  const stars = (pattern.match(/\*/g) || []).length;
  return 10000 - stars * 100 + pattern.replace(/\*/g, '').length;
}

function bestPattern(keys, code) {
  let best = null;
  let bestScore = -1;
  for (const key of keys) {
    const score = patternScore(key, code);
    if (score > bestScore) { best = key; bestScore = score; }
  }
  return best;
}

function resolve(value, code) {
  if (Array.isArray(value)) return value.map((v) => resolve(v, code));
  if (value && typeof value === 'object') {
    const out = {};
    for (const [key, val] of Object.entries(value)) {
      if (key.endsWith('ByType') && isObject(val)) {
        const target = key.slice(0, -6);
        const best = bestPattern(Object.keys(val), code);
        if (best != null) out[target] = resolve(val[best], code);
      } else {
        out[key] = resolve(val, code);
      }
    }
    return out;
  }
  return value;
}

const sources = [];
const sourcesByBase = new Map();
for (const file of walk(entitiesDir)) {
  let obj;
  try {
    obj = loadSourceFile(file);
  } catch (err) {
    console.error('skip', file, err.message);
    continue;
  }
  if (!obj || !obj.code || !obj.class) continue;
  const codes = expandCodes(obj);
  const source = { file, obj, codes, codeSet: new Set(codes) };
  sources.push(source);
  const list = sourcesByBase.get(obj.code) || [];
  list.push(source);
  sourcesByBase.set(obj.code, list);
}

function sourceCandidates(compiledCode) {
  const out = [];
  for (const source of sources) {
    const base = source.obj.code;
    if (compiledCode === base || compiledCode.startsWith(base + '-')) out.push(source);
  }
  return out;
}

function findSource(compiledCode) {
  let best = null;
  let bestLen = -1;
  for (const source of sourceCandidates(compiledCode)) {
    const base = source.obj.code;
    const score = source.codeSet.has(compiledCode) ? 100000 + base.length : base.length;
    if (score > bestLen) { best = source; bestLen = score; }
  }
  return best;
}

function num(value, fallback = 0) {
  const n = Number(value);
  return Number.isFinite(n) ? n : fallback;
}

function getv(obj, ...names) {
  if (!obj) return undefined;
  for (const name of names) {
    if (Object.prototype.hasOwnProperty.call(obj, name)) return obj[name];
  }
  const lower = names.map((name) => name.toLowerCase());
  for (const [key, value] of Object.entries(obj)) {
    if (lower.includes(key.toLowerCase())) return value;
  }
  return undefined;
}

function behavior(server, code) {
  return (server.behaviors || []).find((b) => b.code === code);
}

function resolveQuantity(q, code) {
  q = resolve(q, code);
  if (!q) return { avg: 1, var: 0 };
  if (typeof q === 'number') return { avg: q, var: 0 };
  return { avg: num(q.avg, 1), var: num(q.var, 0) };
}

function normalizeSound(value) {
  if (!value) return null;
  const prefix = (p) => String(p).startsWith('sounds/') ? String(p) : 'sounds/' + String(p);
  if (typeof value === 'string') {
    return { path: prefix(value), pitchAvg: 1, pitchVar: 0.25, volumeAvg: 1, volumeVar: 0, range: 32 };
  }
  if (typeof value !== 'object' || !value.path) return null;
  const hasPitch = Boolean(value.pitch);
  return {
    path: prefix(value.path),
    pitchAvg: hasPitch ? num(value.pitch.avg, 1) : 1,
    pitchVar: hasPitch ? num(value.pitch.var, 0) : 0.25,
    volumeAvg: num(value.volume && value.volume.avg, 1),
    volumeVar: num(value.volume && value.volume.var, 0),
    range: num(value.range, 32),
  };
}

function buildServerConfig(source, code) {
  // Merge top-level behaviorConfigs into the behavior entries listed by the
  // server side. This mirrors EntityProperties.Load: server.behaviors selects
  // and enables behaviors, behaviorConfigs supplies their JSON parameters.
  const rawServer = resolve({ server: source.server, serverByType: source.serverByType }, code).server || {};
  const rawConfigs = resolve({ cfg: source.behaviorConfigs, cfgByType: source.behaviorConfigsByType }, code).cfg || {};
  const listed = Array.isArray(rawServer.behaviors) ? rawServer.behaviors : [];
  const behaviors = [];
  for (const raw of listed) {
    if (!raw || !raw.code) continue;
    const cfg = rawConfigs[raw.code];
    const merged = isObject(cfg) ? mergeObjects(cfg, raw) : { ...raw };
    const resolved = resolve(merged, code);
    if (resolved.enabled === false) continue;
    delete resolved.enabled;
    behaviors.push(resolved);
  }
  const byCode = {};
  for (const b of behaviors) {
    if (!b.code) continue;
    // Only one behavior of each code is normally registered. Keep the last
    // entry like the vanilla registry does.
    byCode[b.code] = b;
  }
  const server = { ...rawServer, behaviors };
  return { server, behaviorConfigs: rawConfigs, byCode };
}

const excludedClasses = new Set([
  'EntityPlayer','EntityItem','EntityProjectile','EntityThrownStone','EntityThrownItem',
  'EntityThrownBeenade','EntityThrownSnowball','EntityBoat','EntityBoatConstruction',
  'EntityBobber','EntityBlockfalling','EntityElevator','EntityEchoChamber',
  'EntityLibraryResonator','EntityStrawDummy','EntityArmorStand',
  'EntityTestShip','EntityChunky'
]);

function compiledHealth(compiledEntity, server) {
  const bh = behavior(server, 'health');
  const current = bh ? num(bh.currenthealth, 15) : 15;
  const max = bh ? num(bh.maxhealth, current) : current;
  return { current, max };
}

const catalog = [];
for (const entity of compiled) {
  const code = entity.code;
  const source = findSource(code);
  if (!source) continue;
  const obj = source.obj;

  let server;
  let byCode;
  try {
    const built = buildServerConfig(obj, code);
    server = built.server;
    byCode = built.byCode;
  } catch (err) {
    console.error('skip behaviors', code, err.message);
    continue;
  }

  const clientConfig = resolve({ client: obj.client, clientByType: obj.clientByType }, code).client || {};
  const rawSpawn = resolve((obj.server && obj.server.spawnconditions) || {}, code);
  const attributes = resolve({ attributes: obj.attributes, attributesByType: obj.attributesByType }, code).attributes || {};
  const health = compiledHealth(entity, server);
  if (health.max <= 0) continue;

  const taskBehavior = byCode.taskai;
  const rawTasks = taskBehavior && Array.isArray(taskBehavior.aitasks) ? taskBehavior.aitasks : [];
  const tasks = rawTasks.filter((t) => t && t.code && t.enabled !== false);
  const harvest = byCode.harvestable;
  const drops = [];
  const rawDrops = (harvest && harvest.drops) ||
    (Array.isArray(attributes.harvestableDrops) ? attributes.harvestableDrops : []);
  if (Array.isArray(rawDrops)) {
    for (const drop of rawDrops) {
      if (!drop || !drop.code) continue;
      const q = resolveQuantity(drop.quantity, code);
      drops.push({
        type: drop.type === 'block' ? 0 : 1,
        code: drop.code,
        avg: q.avg,
        var: q.var,
      });
    }
  }

  const despawnBehavior = byCode.despawn;
  const emotionsBehavior = byCode.emotionstates;
  const spawn = (rawSpawn && Object.keys(rawSpawn).length ? rawSpawn : (server.spawnconditions || null));
  const runtime = spawn && spawn.runtime ? resolve(spawn.runtime, code) : null;
  const worldgen = spawn && spawn.worldgen ? resolve(spawn.worldgen, code) : null;
  const tags = obj.tags || [];
  const rawDiet = attributes.creatureDiet || null;
  const pathfinder = (server.attributes && server.attributes.pathfinder) || {};
  const diet = rawDiet ? {
    foodCategories: rawDiet.foodCategories || [],
    weightedFoodTags: (rawDiet.weightedFoodTags || []).map((tag) => ({
      code: tag.code,
      weight: num(tag.weight, 1),
    })),
    skipFoodTags: rawDiet.skipFoodTags || [],
  } : null;

  // `EntityAnimalBot`/`EntityPlayerBot` are kept for `/npc` (never natural spawns).
  const isBot = entity.class === 'EntityPlayerBot' || entity.class === 'EntityAnimalBot';
  if (excludedClasses.has(entity.class) || (tags.includes('bot') && !isBot) || code === 'player' || code === 'item') {
    continue;
  }

  const flying = entity.class === 'EntityButterfly' || tasks.some((t) => String(t.code || '').startsWith('fly'));
  const aquatic = entity.class === 'EntityFish' || tags.includes('fish') || tags.includes('aquatic');
  const runtimeGroup = runtime && runtime.group ? String(runtime.group) : '';
  const hostileClass = ['EntityDrifter','EntityLocust','EntityShiver','EntityBell','EntityEidolon','EntityErel'].includes(entity.class)
    || ['drifter-','locust-','shiver-','bell-','bowtorn-','erel-','eidolon-'].some((p) => code.startsWith(p));
  const hostile = runtimeGroup === 'hostile' || tags.includes('hostile') || tags.includes('predator') || tags.includes('ferocious') || hostileClass;
  const speeds = tasks.map((t) => num(t.movespeed, 0)).filter((v) => v > 0);
  const speed = speeds.length ? Math.max(...speeds) * 20 : 0.4;

  const tasksClean = tasks.map((t) => {
    // Vintage Story's JSON reader is case-insensitive. Several official files
    // use camelCase variants of AiTaskBase field names.
    const tl = {};
    for (const [key, value] of Object.entries(t)) tl[key.toLowerCase()] = value;
    return {
      code: String(t.code),
      id: typeof t.id === 'string' ? t.id : '',
      slot: num(tl.slot, 0),
      priority: num(tl.priority, 0.5),
      priorityForCancel: num(tl.priorityforcancel, num(tl.priority, 0.5)),
      movespeed: num(tl.movespeed, 0.02) * 20,
      seekingRange: num(tl.seekingrange, 20),
      fleeingDistance: num(tl.fleeingdistance, 32),
      executionChance: num(tl.executionchance, 0.1),
      minCooldown: num(tl.mincooldown, 1000),
      maxCooldown: num(tl.maxcooldown, 2000),
      minCooldownHours: num(tl.mincooldownhours, 0),
      maxCooldownHours: num(tl.maxcooldownhours, 0),
      damage: num(tl.damage, 2),
      damageTier: num(tl.damagetier, 0),
      damageType: tl.damagetype || 'BluntAttack',
      entityCodes: tl.entitycodes || [],
      whenInEmotionState: tl.wheninemotionstate || null,
      whenNotInEmotionState: tl.whennotinemotionstate || null,
      minDayLight: tl.mindaylight == null ? -1 : num(tl.mindaylight, -1),
      attackRange: num(tl.attackrange, 3),
      animation: tl.animation || null,
      animationSpeed: num(tl.animationspeed, 1),
      projectileCode: tl.projectilecode || null,
      projectileDamage: num(tl.projectiledamage, num(tl.damage, 0)),
      durationMs: num(tl.durationms, 0),
      releaseAtMs: num(tl.releaseatms, 0),
      minDuration: num(tl.minduration, 0),
      maxDuration: num(tl.maxduration, 0),
      params: t,
    };
  });

  const hitboxX = num(entity.collision_box_length, 6000000) / 10240000;
  const hitboxY = num(entity.collision_box_height, 13000000) / 10240000;
  const deadHitboxY = num(entity.dead_collision_box_height, entity.collision_box_height) / 10240000;
  const eyeHeight = num(entity.eye_height, hitboxY * 0.9 * 10240000) / 10240000;
  const rawSounds = resolve({ sounds: obj.sounds, soundsByType: obj.soundsByType }, code).sounds || {};
  const sounds = {};
  for (const key of ['hurt', 'death', 'idle', 'attack']) {
    const sound = normalizeSound(rawSounds[key]);
    if (sound) sounds[key] = sound;
  }

  const animationSpeeds = {};
  for (const anim of clientConfig.animations || []) {
    if (!anim || !anim.code) continue;
    animationSpeeds[String(anim.code).toLowerCase()] = num(anim.animationSpeed, 1);
  }

  // Raw EntityType properties with vanilla `EntityType` defaults. The AI,
  // physics and spawner ports read these exactly like `CreateProperties`.
  const rp = (name, def) => {
    const v = resolve({ v: getv(obj, name), vByType: getv(obj, name + 'ByType') }, code).v;
    return v === undefined || v === null ? def : v;
  };
  const vec2 = (v, def) => (v && typeof v === 'object') ? { x: num(v.x, def ? def.x : 0), y: num(v.y, def ? def.y : 0) } : def;
  const hitBox = rp('hitboxSize', null);
  const deadHitBox = rp('deadHitboxSize', null);
  const collisionBoxSize = vec2(rp('collisionBoxSize', null), null) || vec2(hitBox, null) || { x: 0.5, y: 0.5 };
  const deadCollisionBoxSize = vec2(rp('deadCollisionBoxSize', null), null) || vec2(deadHitBox, null) || { x: 0.5, y: 0.25 };
  const fallDamageMultiplier = num(rp('fallDamageMultiplier', 1), 1);
  const eyeHeightRaw = num(rp('eyeHeight', 0.1), 0.1);
  const props = {
    habitat: String(rp('habitat', 'Land')),
    collisionBoxSize,
    deadCollisionBoxSize,
    selectionBoxSize: vec2(rp('selectionBoxSize', null), null) || vec2(hitBox, null) || collisionBoxSize,
    deadSelectionBoxSize: vec2(rp('deadSelectionBoxSize', null), null) || vec2(deadHitBox, null) || deadCollisionBoxSize,
    eyeHeight: eyeHeightRaw,
    swimmingEyeHeight: num(rp('swimmingEyeHeight', eyeHeightRaw), eyeHeightRaw),
    weight: num(rp('weight', 25), 25),
    canClimb: rp('canClimb', false) === true,
    canClimbAnywhere: rp('canClimbAnywhere', false) === true,
    fallDamageMultiplier,
    fallDamage: fallDamageMultiplier > 0,
    climbTouchDistance: num(rp('climbTouchDistance', 0.5), 0.5),
    rotateModelOnClimb: rp('rotateModelOnClimb', false) === true,
    knockbackResistance: num(rp('knockbackResistance', 0), 0),
    idleSoundChance: num(rp('idleSoundChance', 0.05), 0.05),
  };
  const serverAttributes = (server.attributes && resolve(server.attributes, code)) || {};
  const clientAnimations = (clientConfig.animations || [])
    .filter((anim) => anim && anim.code)
    .map((anim) => ({
      code: String(anim.code).toLowerCase(),
      animation: String(anim.animation || anim.code).toLowerCase(),
      animationSpeed: num(anim.animationSpeed, 1),
      easeInSpeed: num(anim.easeInSpeed, 10),
      easeOutSpeed: num(anim.easeOutSpeed, 10),
      weight: num(anim.weight, 1),
      blendMode: anim.blendMode || 'Add',
      triggeredBy: anim.triggeredBy || null,
      supressDefaultAnimation: anim.supressDefaultAnimation === true,
    }));
  // Shape animation timing (`Animation.QuantityFrames`, `OnAnimationEnd`,
  // `OnActivityStopped`) for the server animator.
  const shapeAnimations = {};
  const shapeBase = clientConfig.shape && clientConfig.shape.base;
  if (shapeBase) {
    const vars = Object.fromEntries((entity.variants || []).map((v) => [v.code, v.value]));
    let rel = String(shapeBase).replace(/^game:/, '').replace(/\{([^}]+)\}/g, (_, k) => vars[k] || '');
    // `survival` and `game` folders both make up the `game:` domain.
    let shapeFile = path.join(ROOT, 'shapes', rel + '.json');
    if (!fs.existsSync(shapeFile)) {
      shapeFile = path.join(ROOT, '..', 'game', 'shapes', rel + '.json');
    }
    try {
      const shape = eval('(' + fs.readFileSync(shapeFile, 'utf8') + ')');
      for (const anim of shape.animations || []) {
        if (!anim || !anim.code) continue;
        shapeAnimations[String(anim.code).toLowerCase()] = {
          quantityFrames: num(anim.quantityframes, 1),
          onAnimationEnd: String(anim.onAnimationEnd || 'Repeat'),
          onActivityStopped: String(anim.onActivityStopped || 'Stop'),
        };
      }
    } catch (err) {
      // Shape missing for this variant: the server falls back to fixed timing.
    }
  }

  const spawnConditions = spawn ? {
    runtime: runtime || null,
    worldgen: worldgen || null,
    climate: spawn.climate ? resolve(spawn.climate, code) : null,
  } : null;

  catalog.push({
    code,
    class: entity.class,
    props,
    serverAttributes,
    clientAnimations,
    shapeAnimations,
    spawnConditions,
    variants: Object.fromEntries((entity.variants || []).map((v) => [v.code, v.value])),
    health: health.current,
    maxHealth: health.max,
    weight: Math.max(1, num(resolve({ weight: obj.weight, weightByType: obj.weightByType }, code).weight, num(entity.weight, 1) > 5000 ? num(entity.weight, 1) / 256 : num(entity.weight, 1))),
    habitat: num(entity.habitat, 1),
    canClimb: entity.can_climb === true,
    fallDamageMultiplier: num(resolve({ v: obj.fallDamageMultiplier, vByType: obj.fallDamageMultiplierByType }, code).v, 1),
    knockbackResistance: num(resolve({ v: obj.knockbackResistance, vByType: obj.knockbackResistanceByType }, code).v, 0),
    hitboxX,
    hitboxY,
    deadHitboxY,
    eyeHeight: eyeHeight > 0 ? eyeHeight : hitboxY * 0.9,
    flying,
    aquatic,
    hostile,
    speed,
    pathfinder: {
      minTurnAnglePerSec: num(pathfinder.minTurnAnglePerSec, 250),
      maxTurnAnglePerSec: num(pathfinder.maxTurnAnglePerSec, 450),
    },
    tags,
    diet,
    attributes,
    behaviors: byCode,
    tasks: tasksClean,
    drops,
    harvestDuration: num(harvest && harvest.duration, 5),
    despawn: despawnBehavior ? {
      minPlayerDistance: num(despawnBehavior.minPlayerDistance, -1),
      minSeconds: num(despawnBehavior.minSeconds, 30),
      belowLightLevel: num(despawnBehavior.belowLightLevel, -1),
      afterDays: num(despawnBehavior.afterDays, 0),
    } : null,
    emotions: (emotionsBehavior && Array.isArray(emotionsBehavior.states) ? emotionsBehavior.states : [])
      .filter((e) => e && e.code && e.enabled !== false)
      .map((e) => ({
        code: e.code,
        duration: num(e.duration, 0),
        chance: num(e.chance, 1),
        priority: num(e.priority, 0),
        slot: num(e.slot, 0),
        accumType: e.accumType || 'max',
        whenHealthRelBelow: e.whenHealthRelBelow,
        entityCodes: e.entityCodes || [],
      })),
    sounds,
    idleSoundChance: num(obj.idleSoundChance, 0.3),
    animationSpeeds,
    natural: Boolean(!tags.includes('bot') && !['EntityTrader','EntityVillager','EntityPlayerBot','EntityAnimalBot'].includes(entity.class) && (runtime || worldgen)),
    spawnGroup: runtimeGroup || (worldgen ? 'passive' : null),
    spawn: runtime ? {
      chance: num(getv(runtime, 'chance'), 1),
      maxQuantity: Math.max(num(getv(runtime, 'maxQuantity'), 20), num(runtime.maxQuantityByGroup && runtime.maxQuantityByGroup.maxQuantity, 0)),
      maxGroupCode: runtime.maxQuantityByGroup && runtime.maxQuantityByGroup.code ? String(runtime.maxQuantityByGroup.code) : null,
      spawnCapPlayerScaling: num(getv(runtime, 'spawnCapPlayerScaling'), 1),
      minDistance: num(getv(runtime, 'minDistanceToPlayer', 'MinDistanceToPlayer'), 18),
      minLight: num(getv(runtime, 'minLightLevel', 'MinLightLevel'), 0),
      maxLight: num(getv(runtime, 'maxLightLevel', 'MaxLightLevel'), 32),
      lightLevelType: String(getv(runtime, 'lightLevelType', 'LightLevelType') || 'MaxLight'),
      minY: num(getv(runtime, 'minY', 'MinY'), 0),
      maxY: num(getv(runtime, 'maxY', 'MaxY'), 2),
      groupAvg: num(runtime.groupSize && runtime.groupSize.avg, 1),
      groupVar: num(runtime.groupSize && runtime.groupSize.var, 0),
      inside: runtime.insideBlockCodes || ['air'],
      surface: runtime.tryOnlySurface === true,
      requireSolidGround: getv(runtime, 'requireSolidGround', 'RequireSolidGround') !== false,
      habitatSize: num(getv(runtime, 'habitatSize', 'HabitatSize'), 2),
      climateValueMode: String(getv(runtime, 'climateValueMode', 'ClimateValueMode') || 'WorldGenValues'),
      companions: runtime.companions || [],
      minTemp: num(spawn.climate && spawn.climate.minTemp, -40),
      maxTemp: num(spawn.climate && spawn.climate.maxTemp, 40),
      minRain: num(spawn.climate && spawn.climate.minRain, 0),
      maxRain: num(spawn.climate && spawn.climate.maxRain, 1),
      minForest: num(spawn.climate && spawn.climate.minForest, 0),
      maxForest: num(spawn.climate && spawn.climate.maxForest, 1),
      minShrubs: num(spawn.climate && spawn.climate.minShrubs, 0),
      maxShrubs: num(spawn.climate && spawn.climate.maxShrubs, 1),
      minForestOrShrubs: num(spawn.climate && spawn.climate.minForestOrShrubs, 0),
    } : worldgen ? {
      chance: num(worldgen.TriesPerChunk && worldgen.TriesPerChunk.avg, 0.01) * 0.1,
      maxQuantity: 4,
      minDistance: 16,
      minLight: num(worldgen.minLightLevel, 0),
      maxLight: 15,
      groupAvg: num(worldgen.groupSize && worldgen.groupSize.avg, 1),
      groupVar: num(worldgen.groupSize && worldgen.groupSize.var, 0),
      inside: worldgen.insideBlockCodes || ['air'],
      surface: worldgen.tryOnlySurface === true,
      companions: worldgen.companions || [],
      worldgen: true,
      minTemp: num(spawn.climate && spawn.climate.minTemp, -100),
      maxTemp: num(spawn.climate && spawn.climate.maxTemp, 100),
      minRain: num(spawn.climate && spawn.climate.minRain, 0),
      maxRain: num(spawn.climate && spawn.climate.maxRain, 1),
      minForest: num(spawn.climate && spawn.climate.minForest, 0),
      maxForest: num(spawn.climate && spawn.climate.maxForest, 1),
      minShrubs: num(spawn.climate && spawn.climate.minShrubs, 0),
      maxShrubs: num(spawn.climate && spawn.climate.maxShrubs, 1),
      minForestOrShrubs: num(spawn.climate && spawn.climate.minForestOrShrubs, 0),
    } : null,
  });
}

catalog.sort((a, b) => a.code.localeCompare(b.code));
fs.writeFileSync(outPath, JSON.stringify(catalog));
console.log('wrote', outPath, 'mobs', catalog.length, 'bytes', fs.statSync(outPath).size);
console.log('hostile', catalog.filter((m) => m.hostile).length, 'flying', catalog.filter((m) => m.flying).length, 'aquatic', catalog.filter((m) => m.aquatic).length);
