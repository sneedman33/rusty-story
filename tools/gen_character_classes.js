// Convert the JSON5 character class/trait assets into the runtime catalog.
const fs = require('fs');

function parse(path) {
  return eval('(' + fs.readFileSync(path, 'utf8') + ')');
}

const traitsPath = process.argv[2] || 'extracted-client/assets/survival/config/traits.json';
const classesPath = process.argv[3] || 'extracted-client/assets/survival/config/characterclasses.json';
const outPath = process.argv[4] || 'data/character-classes.json';

const traits = parse(traitsPath);
const classes = parse(classesPath);
const catalog = {
  classes: classes
    .filter((entry) => entry.enabled !== false)
    .map((entry) => ({
      code: entry.code,
      traits: entry.traits || [],
      gear: (entry.gear || []).map((gear) => ({
        type: gear.type === 'block' ? 0 : 1,
        code: gear.code,
      })),
    })),
  traits: traits.map((entry) => ({
    code: entry.code,
    type: entry.type || 'positive',
    attributes: entry.attributes || {},
  })),
};
fs.writeFileSync(outPath, JSON.stringify(catalog, null, 2) + '\n');
console.log(`wrote ${outPath}: ${catalog.classes.length} classes, ${catalog.traits.length} traits`);
