using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Text;
using Vintagestory.API.Common;
using Vintagestory.API.MathTools;
using Vintagestory.API.Server;
using Vintagestory.API.Util;
using Vintagestory.ServerMods;

public class WgenSurfaceProbe : ModSystem
{
    private ICoreServerAPI api;

    public override bool ShouldLoad(EnumAppSide side) => side == EnumAppSide.Server;
    public override double ExecuteOrder() => 0.99;

    public override void StartServerSide(ICoreServerAPI api)
    {
        this.api = api;
        if (Environment.GetEnvironmentVariable("WGEN_NO_STRUCTURES") != null)
            TerraGenConfig.GenerateStructures = false;
        if (Environment.GetEnvironmentVariable("WGEN_NO_VEGETATION") != null)
            TerraGenConfig.GenerateVegetation = false;
        if (Environment.GetEnvironmentVariable("WGEN_NO_STORY") != null)
            api.World.Config.SetBool("loreContent", false);
        api.Event.ServerRunPhase(EnumServerRunPhase.RunGame, Run);
    }

    private void Run()
    {
        if (Environment.GetEnvironmentVariable("WGEN_SURFACE_TEST") == null
            && Environment.GetEnvironmentVariable("WGEN_DUMP_ONLY") == null
            && Environment.GetEnvironmentVariable("WGEN_DUMP_HOTSPRINGS") == null
            && Environment.GetEnvironmentVariable("WGEN_DUMP_ASSETS") == null
            && Environment.GetEnvironmentVariable("WGEN_DUMP_STRUC_ORDER") == null
            && Environment.GetEnvironmentVariable("WGEN_LOAD_DUMP") == null
            && Environment.GetEnvironmentVariable("WGEN_CLIMATE_DEBUG") == null
            && Environment.GetEnvironmentVariable("WGEN_DUNGEON_DUMP") == null
            && Environment.GetEnvironmentVariable("WGEN_TERRAIN_DEBUG") == null) return;
        string dir = Environment.GetEnvironmentVariable("WGEN_PROBE_DIR") ?? "/tmp/opencode/surface";
        Directory.CreateDirectory(dir);
        DumpBlockIds(Path.Combine(dir, "blockids.tsv"));

        if (Environment.GetEnvironmentVariable("WGEN_DUMP_STRUC_ORDER") != null)
        {
          try
          {
            int ox = int.Parse(Environment.GetEnvironmentVariable("WGEN_DUMP_CHUNK_X") ?? "16005");
            int oz = int.Parse(Environment.GetEnvironmentVariable("WGEN_DUMP_CHUNK_Z") ?? "16000");
            var flags2 = BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Instance;
            var gs2 = api.ModLoader.GetModSystem<GenStructures>();
            File.AppendAllText(Path.Combine(dir, "steps.txt"), $"gs={gs2 != null}\n");
            var scfg2 = gs2.GetType().GetField("scfg", flags2).GetValue(gs2);
            File.AppendAllText(Path.Combine(dir, "steps.txt"), $"scfg={scfg2 != null}\n");
            var arr = (WorldGenStructure[])scfg2.GetType().GetField("Structures", BindingFlags.Public | BindingFlags.Instance).GetValue(scfg2);
            File.AppendAllText(Path.Combine(dir, "steps.txt"), $"arr={arr != null} len={arr?.Length}\n");
            arr = (WorldGenStructure[])arr.Clone();
            float mult = (float)scfg2.GetType().GetField("ChanceMultiplier", BindingFlags.Public | BindingFlags.Instance).GetValue(scfg2);
            var rr = new LCGRandom(api.World.Seed + 1090);
            rr.InitPositionSeed(ox, oz);
            arr.Shuffle(rr);

            int wh = api.WorldManager.MapSizeY;
            string hmFile = Environment.GetEnvironmentVariable("WGEN_HEIGHTMAP_FILE");
            int[] hmap = new int[1024];
            if (hmFile != null)
            {
                string[] lines = File.ReadAllLines(hmFile);
                for (int hi = 0; hi < 1024 && hi < lines.Length; hi++) hmap[hi] = int.Parse(lines[hi]);
            }
            var sb2 = new StringBuilder();
            for (int si = 0; si < arr.Length; si++)
            {
                var st = arr[si];
                sb2.Append("order ").Append(si).Append(' ').Append(st.Code).Append(' ').Append(st.Name)
                   .Append(" chance=").Append(st.Chance).Append(" mult=").Append(mult).Append('\n');
                float chance = st.Chance * mult;
                while (chance-- > rr.NextFloat())
                {
                    int dx = rr.NextInt(32);
                    int dz = rr.NextInt(32);
                    sb2.Append("rawdraw ").Append(si).Append(' ').Append(st.Code).Append(' ').Append(dx).Append(' ').Append(dz).Append('\n');
                    int ys = hmFile != null ? hmap[dz * 32 + dx]
                        : api.World.BlockAccessor.GetTerrainMapheightAt(new BlockPos(ox * 32 + dx, 0, oz * 32 + dz));
                    if (ys <= 0 || ys >= wh - 15) continue;
                    int y;
                    if (st.Placement == EnumStructurePlacement.Underground)
                    {
                        if (st.Depth != null) y = ys - (int)st.Depth.nextFloat(1f, rr);
                        else y = 8 + rr.NextInt(Math.Max(1, ys - 8 - 5));
                    }
                    else y = ys;
                    sb2.Append("draw ").Append(si).Append(' ').Append(st.Code).Append(' ').Append(st.Name)
                       .Append(' ').Append(ox * 32 + dx).Append(' ').Append(y).Append(' ').Append(oz * 32 + dz).Append('\n');
                }
            }
            File.WriteAllText(Path.Combine(dir, "struc_order.txt"), sb2.ToString());
            File.WriteAllText(Path.Combine(dir, "result.txt"), "struc order dumped\n");
          }
          catch (Exception ex)
          {
            File.WriteAllText(Path.Combine(dir, "error.txt"), ex.ToString());
          }
          return;
        }

        if (Environment.GetEnvironmentVariable("WGEN_DUMP_ASSETS") != null)
        {
            var paths = new[] {
                "schematics/underground/small", "schematics/underground/medium",
                "schematics/underground/large", "schematics/underground/lakes",
                "schematics/translocator", "schematics/vug/milkyquartz",
                "schematics/vug/rosequartz", "schematics/surface/housetiny",
                "schematics/surface/housesmall", "schematics/surface/housemedium"
            };
            var sb = new StringBuilder();
            foreach (string path in paths)
            {
                sb.Append("## ").Append(path).Append('\n');
                foreach (var asset in api.Assets.GetManyInCategory("worldgen", path, "game"))
                    sb.Append(asset.Location.Path).Append('\n');
            }
            File.WriteAllText(Path.Combine(dir, "asset_order.txt"), sb.ToString());
            File.WriteAllText(Path.Combine(dir, "result.txt"), "assets dumped\n");
            return;
        }

        if (Environment.GetEnvironmentVariable("WGEN_DUMP_HOTSPRINGS") != null)
        {
            int hx0 = int.Parse(Environment.GetEnvironmentVariable("WGEN_DUMP_CHUNK_X") ?? "16000");
            int hz0 = int.Parse(Environment.GetEnvironmentVariable("WGEN_DUMP_CHUNK_Z") ?? "16000");
            int hw = int.Parse(Environment.GetEnvironmentVariable("WGEN_DUMP_RADIUS") ?? "3");
            var sb = new StringBuilder();
            for (int cx2 = hx0 - hw; cx2 <= hx0 + hw; cx2++)
                for (int cz2 = hz0 - hw; cz2 <= hz0 + hw; cz2++)
                {
                    var mc2 = api.World.BlockAccessor.GetMapChunk(cx2, cz2);
                    var data2 = mc2?.GetModdata<Dictionary<Vec3i, HotSpringGenData>>("hotspringlocations");
                    if (data2 == null) continue;
                    foreach (var pair in data2)
                        sb.Append(cx2).Append(' ').Append(cz2).Append(' ')
                          .Append(pair.Key.X).Append(' ').Append(pair.Key.Y).Append(' ').Append(pair.Key.Z)
                          .Append(' ').Append(pair.Value.horRadius.ToString("R")).Append('\n');
                }
            File.WriteAllText(Path.Combine(dir, "hotsprings.txt"), sb.ToString());
            File.WriteAllText(Path.Combine(dir, "result.txt"), "hotsprings dumped\n");
            return;
        }

        if (Environment.GetEnvironmentVariable("WGEN_CLIMATE_DEBUG") != null)
        {
            var gm = api.ModLoader.GetModSystem<GenMaps>();
            var cg = gm.climateGen;
            var flagsDbg = BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Instance;
            string[] spec = Environment.GetEnvironmentVariable("WGEN_CLIMATE_DEBUG").Split(',');
            int xCoord = int.Parse(spec[0]);
            int zCoord = int.Parse(spec[1]);
            int cs = spec.Length > 2 ? int.Parse(spec[2]) : 20;
            int[] top = cg.GenLayer(xCoord, zCoord, cs, cs);
            var sb = new StringBuilder();
            sb.Append("top");
            for (int i = 0; i < top.Length; i++) sb.Append(' ').Append(top[i]);
            sb.Append('\n');
            var parent = (MapLayerBase)cg.GetType().BaseType.GetField("parent", flagsDbg).GetValue(cg);
            var noiseX = (NormalizedSimplexNoise)cg.GetType().GetField("noisegenX", flagsDbg).GetValue(cg);
            var noiseY = (NormalizedSimplexNoise)cg.GetType().GetField("noisegenY", flagsDbg).GetValue(cg);
            float intensity = (float)cg.GetType().GetField("intensity", flagsDbg).GetValue(cg);
            int margin = (int)Math.Ceiling(intensity);
            int[] parentData = parent.GenLayer(xCoord - margin, zCoord - margin, cs + 2 * margin, cs + 2 * margin);
            sb.Append("parent").Append(' ').Append(xCoord - margin).Append(' ').Append(zCoord - margin)
              .Append(' ').Append(cs + 2 * margin).Append(' ').Append(cs + 2 * margin);
            for (int i = 0; i < parentData.Length; i++) sb.Append(' ').Append(parentData[i]);
            sb.Append('\n');
            int ox = (int)((double)intensity * noiseX.Noise(xCoord + margin, zCoord + margin));
            int oy = (int)((double)intensity * noiseY.Noise(xCoord + margin, zCoord + margin));
            sb.Append("cell0 ").Append(ox).Append(' ').Append(oy).Append(' ').Append(margin)
              .Append(' ').Append(GameMath.Mod(0 + ox + margin / 2, cs + 2 * margin)).Append(' ')
              .Append(GameMath.Mod(0 + oy + margin / 2, cs + 2 * margin)).Append('\n');
            double rawNy = noiseY.Noise(xCoord + 4 + margin, zCoord + 0 + margin);
            sb.Append("raw ").Append(rawNy.ToString("R")).Append(' ').Append(((double)intensity).ToString("R")).Append('\n');
            int padded = cs + 2 * margin;
            for (int yy = 0; yy < cs; yy++)
                for (int xx = 0; xx < cs; xx++)
                {
                    int wox = (int)((double)intensity * noiseX.Noise(xCoord + xx + margin, zCoord + yy + margin));
                    int woy = (int)((double)intensity * noiseY.Noise(xCoord + xx + margin, zCoord + yy + margin));
                    int nx = GameMath.Mod(xx + wox + margin / 2, padded);
                    int ny = GameMath.Mod(yy + woy + margin / 2, padded);
                    sb.Append("wobble ").Append(xCoord + xx).Append(' ').Append(zCoord + yy)
                      .Append(' ').Append(wox).Append(' ').Append(woy).Append(' ').Append(nx).Append(' ').Append(ny)
                      .Append(' ').Append(parentData[ny * padded + nx]).Append('\n');
                }
            File.WriteAllText(Path.Combine(dir, "climate_debug.txt"), sb.ToString());
            return;
        }

        if (Environment.GetEnvironmentVariable("WGEN_DUNGEON_DUMP") != null)
        {
            var flagsD = BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Instance;
            var sys = api.ModLoader.GetModSystem<ModSystemTiledDungeons>();
            var cfg = sys.Tcfg;
            var dungeons = (Array)cfg.GetType().GetField("Dungeons", flagsD).GetValue(cfg);
            var sb = new StringBuilder();
            foreach (var dungeonObj in dungeons)
            {
                var d = dungeonObj;
                var code = (string)d.GetType().GetField("Code", flagsD).GetValue(d);
                if (code != "refinerynew") continue;
                var tiles = (System.Collections.IEnumerable)d.GetType().GetField("Tiles", flagsD).GetValue(d);
                foreach (var tileObj in tiles)
                {
                    var tile = tileObj;
                    var tileCode = (string)tile.GetType().GetField("Code", flagsD).GetValue(tile);
                    var names = (string[])tile.GetType().GetField("CachedNames", flagsD).GetValue(tile);
                    sb.Append("tile ").Append(tileCode).Append(" names=").Append(string.Join(",", names)).Append('\n');
                    var schems = (Array)tile.GetType().GetField("ResolvedSchematics", flagsD).GetValue(tile);
                    if (schems == null) continue;
                    for (int si = 0; si < Math.Min(schems.Length, 2); si++)
                    {
                        var rotations = (Array)schems.GetValue(si);
                        var sch = rotations.GetValue(0);
                        var conns = (System.Collections.IEnumerable)sch.GetType().GetField("Connectors", flagsD).GetValue(sch);
                        if (conns == null) continue;
                        foreach (var connObj in conns)
                        {
                            var c = connObj;
                            var name = (string)c.GetType().GetField("Name", flagsD).GetValue(c);
                            var targets = (string[])c.GetType().GetField("Targets", flagsD).GetValue(c);
                            var facing = c.GetType().GetField("Facing", flagsD).GetValue(c);
                            var facingName = facing?.GetType().GetProperty("Code")?.GetValue(facing) ?? facing?.ToString();
                            sb.Append("  conn ").Append(name).Append(" -> ").Append(string.Join(",", targets ?? Array.Empty<string>())).Append(" facing ").Append(facingName).Append('\n');
                        }
                    }
                }
            }
            File.WriteAllText(Path.Combine(dir, "dungeons.txt"), sb.ToString());
            Environment.Exit(0);
        }

        string loadSpec = Environment.GetEnvironmentVariable("WGEN_LOAD_DUMP");
        if (loadSpec != null)
        {
            string[] parts = loadSpec.Split(',');
            int lcx = int.Parse(parts[0]);
            int lcz = int.Parse(parts[1]);
            int lr = parts.Length > 2 ? int.Parse(parts[2]) : 0;
            api.WorldManager.LoadChunkColumnPriority(lcx - lr, lcz - lr, lcx + lr, lcz + lr,
                new ChunkLoadOptions
                {
                    KeepLoaded = true,
                    OnLoaded = () =>
                    {
                        for (int dz = -lr; dz <= lr; dz++)
                            for (int dx = -lr; dx <= lr; dx++)
                            {
                                string name = lr == 0 ? "final.tsv" : $"final_{lcx + dx}_{lcz + dz}.tsv";
                                DumpChunk(dir, name, lcx + dx, lcz + dz);
                            }
                        File.WriteAllText(Path.Combine(dir, "result.txt"),
                            $"load-dump chunk={lcx}/{lcz} radius={lr}\n");
                        api.Logger.Event("WGEN_LOAD_DUMP finished");
                        DumpTerrainDebug(dir);
                        if (Environment.GetEnvironmentVariable("WGEN_EXIT_AFTER_DUMP") != null)
                            Environment.Exit(0);
                    }
                });
            return;
        }

        if (Environment.GetEnvironmentVariable("WGEN_DUMP_ONLY") != null)
        {
            int dcx = int.Parse(Environment.GetEnvironmentVariable("WGEN_DUMP_CHUNK_X") ?? "16003");
            int dcz = int.Parse(Environment.GetEnvironmentVariable("WGEN_DUMP_CHUNK_Z") ?? "16003");
            int dr = int.Parse(Environment.GetEnvironmentVariable("WGEN_DUMP_RADIUS") ?? "0");
            for (int dx = -dr; dx <= dr; dx++)
                for (int dz = -dr; dz <= dr; dz++)
                {
                    string name = dr == 0 ? "final.tsv" : $"final_{dcx + dx}_{dcz + dz}.tsv";
                    DumpChunk(dir, name, dcx + dx, dcz + dz);
                }
            File.WriteAllText(Path.Combine(dir, "result.txt"),
                $"dump-only chunk={dcx}/{dcz} radius={dr}\n");
            return;
        }

        int sx = int.Parse(Environment.GetEnvironmentVariable("WGEN_SURFACE_X") ?? "512100");
        int sz = int.Parse(Environment.GetEnvironmentVariable("WGEN_SURFACE_Z") ?? "512100");
        int index = int.Parse(Environment.GetEnvironmentVariable("WGEN_SURFACE_INDEX") ?? "3");
        int cx = sx / 32;
        int cz = sz / 32;

        var gs = api.ModLoader.GetModSystem<GenStructures>();
        var flags = BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Instance;
        var scfg = gs.GetType().GetField("scfg", flags).GetValue(gs);
        var structures = (Array)scfg.GetType().GetField("Structures", BindingFlags.Public | BindingFlags.Instance).GetValue(scfg);
        if (index < 0 || index >= structures.Length)
        {
            File.WriteAllText(Path.Combine(dir, "error.txt"), $"structure index {index} out of range {structures.Length}");
            return;
        }
        var struc = structures.GetValue(index);
        var mapChunk = api.World.BlockAccessor.GetMapChunk(cx, cz);
        var climateMap = mapChunk.MapRegion.ClimateMap;
        var forestMap = mapChunk.MapRegion.ForestMap;
        int rlX = cx % 16;
        int rlZ = cz % 16;
        float facC = (float)climateMap.InnerSize / 16f;
        int cul = climateMap.GetUnpaddedInt((int)(rlX * facC), (int)(rlZ * facC));
        int cur = climateMap.GetUnpaddedInt((int)(rlX * facC + facC), (int)(rlZ * facC));
        int cbl = climateMap.GetUnpaddedInt((int)(rlX * facC), (int)(rlZ * facC + facC));
        int cbr = climateMap.GetUnpaddedInt((int)(rlX * facC + facC), (int)(rlZ * facC + facC));
        int ful = forestMap.GetUnpaddedInt((int)(rlX * facC), (int)(rlZ * facC));
        int fur = forestMap.GetUnpaddedInt((int)(rlX * facC + facC), (int)(rlZ * facC));
        int fbl = forestMap.GetUnpaddedInt((int)(rlX * facC), (int)(rlZ * facC + facC));
        int fbr = forestMap.GetUnpaddedInt((int)(rlX * facC + facC), (int)(rlZ * facC + facC));
        int forest = GameMath.BiLerpRgbColor((sx % 32) / 32f, (sz % 32) / 32f, ful, fur, fbl, fbr);
        int sy = api.World.BlockAccessor.GetTerrainMapheightAt(new BlockPos(sx, 0, sz));
        var pos = new BlockPos(sx, sy, sz);

        DumpChunk(dir, "pre.tsv", cx, cz);
        var method = struc.GetType().GetMethod("TryGenerate", flags);
        bool ok = false;
        string error = "";
        try
        {
            ok = (bool)method.Invoke(struc, new object[] { api.World.BlockAccessor, api.World, pos, cul, cur, cbl, cbr, forest, null });
        }
        catch (Exception e)
        {
            error = e.ToString();
        }
        DumpChunk(dir, "post.tsv", cx, cz);
        File.WriteAllText(Path.Combine(dir, "result.txt"),
            $"index={index} start={sx},{sy},{sz} climate={cul},{cur},{cbl},{cbr} forest={forest} ok={ok}\n{error}\n");
    }

    private void DumpTerrainDebug(string dir)
    {
        string terrainSpec = Environment.GetEnvironmentVariable("WGEN_TERRAIN_DEBUG");
        if (terrainSpec == null) return;
        try {

        var flagsT = BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Instance;
        string[] tp = terrainSpec.Split(',');
        int tcx = int.Parse(tp[0]);
        int tcz = int.Parse(tp[1]);
        int tx = int.Parse(tp[2]);
        int tz = int.Parse(tp[3]);
        var gt = api.ModLoader.GetModSystem<GenTerra>();
        File.AppendAllText(Path.Combine(dir, "steps.txt"), $"gt={gt != null}\n");
        var landforms = gt.GetType().GetField("landforms", flagsT).GetValue(gt);
        if (landforms == null)
        {
            var nlType = gt.GetType().Assembly.GetType("Vintagestory.ServerMods.NoiseLandforms");
            landforms = nlType.GetField("landforms", BindingFlags.Public | BindingFlags.Static).GetValue(null);
        }
        File.AppendAllText(Path.Combine(dir, "steps.txt"), $"landforms={landforms != null}\n");
        var terrainNoise = (NewNormalizedSimplexFractalNoise)gt.GetType().GetField("terrainNoise", flagsT).GetValue(gt);
        var getMap = gt.GetType().GetMethod("GetOrLoadLerpedLandformMap", flagsT);
        var loadedChunk = api.World.BlockAccessor.GetChunk(tcx, 0, tcz);
        File.AppendAllText(Path.Combine(dir, "steps.txt"), $"chunk={loadedChunk != null}\n");
        var mapchunk = loadedChunk?.MapChunk;
        File.AppendAllText(Path.Combine(dir, "steps.txt"), $"mapchunk={mapchunk != null} region={mapchunk?.MapRegion != null} landform={mapchunk?.MapRegion?.LandformMap != null}\n");
        var landLerp = (LerpedWeightedIndex2DMap)getMap.Invoke(gt, new object[] { mapchunk, tcx / 16, tcz / 16 });
        var variants = (Array)landforms.GetType().GetField("LandFormsByIndex", BindingFlags.Public | BindingFlags.Instance).GetValue(landforms);
        float[] weights = new float[variants.Length];
        float baseX = (tcx % 16) * 2f;
        float baseZ = (tcz % 16) * 2f;
        landLerp.WeightsAt(baseX + tx * (2f / 32f), baseZ + tz * (2f / 32f), weights);
        var getOct = gt.GetType().GetMethod("GetInterpolatedOctaves", flagsT);
        object[] args = new object[] { null, null, null };
        var sb = new StringBuilder();
        double[] amps = null; double[] ths = null;
        // Corner octave sets for bilinear interpolation.
        double[][] ca = new double[4][]; double[][] ct = new double[4][];
        float cp = 2f;
        float[][] cornerWeights = new float[4][];
        cornerWeights[0] = landLerp.WeightsAt(baseX, baseZ, new float[variants.Length]);
        cornerWeights[1] = landLerp.WeightsAt(baseX + cp, baseZ, new float[variants.Length]);
        cornerWeights[2] = landLerp.WeightsAt(baseX, baseZ + cp, new float[variants.Length]);
        cornerWeights[3] = landLerp.WeightsAt(baseX + cp, baseZ + cp, new float[variants.Length]);
        for (int c = 0; c < 4; c++)
        {
            ca[c] = new double[9]; ct[c] = new double[9];
            for (int o = 0; o < 9; o++)
            {
                double aSum = 0, tSum = 0;
                for (int i = 0; i < variants.Length; i++)
                {
                    float w = cornerWeights[c][i];
                    if (w == 0f) continue;
                    var variant = variants.GetValue(i);
                    var octs = (double[])variant.GetType().GetField("TerrainOctaves", BindingFlags.Public | BindingFlags.Instance).GetValue(variant);
                    var octThs = (double[])variant.GetType().GetField("TerrainOctaveThresholds", BindingFlags.Public | BindingFlags.Instance).GetValue(variant);
                    aSum += octs[o] * (double)w;
                    tSum += octThs[o] * (double)w;
                }
                ca[c][o] = aSum; ct[c][o] = tSum;
            }
        }
        amps = new double[9]; ths = new double[9];
        float fx = tx / 32f, fz = tz / 32f;
        for (int o = 0; o < 9; o++)
        {
            amps[o] = GameMath.BiLerp(ca[0][o], ca[1][o], ca[2][o], ca[3][o], fx, fz);
            ths[o] = GameMath.BiLerp(ct[0][o], ct[1][o], ct[2][o], ct[3][o], fx, fz);
        }
        // Distortion offset (same formula as GenTerra).
        var dxNoise = (SimplexNoise)gt.GetType().GetField("distort2dx", flagsT).GetValue(gt);
        var dzNoise = (SimplexNoise)gt.GetType().GetField("distort2dz", flagsT).GetValue(gt);
        double wx = tcx * 32 + tx, wz = tcz * 32 + tz;
        SimplexNoise.NoiseFairWarpVector(dxNoise, dzNoise, wx / 400.0, wz / 400.0, out double ddx, out double ddz);
        double mag = (ddx * 4) * (ddx * 4) + (ddz * 4) * (ddz * 4);
        double thr = 40.0 * 40.0, max = 763.6753236814714 * 763.6753236814714;
        double force = mag <= thr ? 0 : ((mag - thr) / mag) * (max / (max - thr));
        force = force * force * (force * force) * ((763.6753236814714 - 40.0) / 763.6753236814714);
        double ox = ddx * 4 * force, oz = ddz * 4 * force;
        var cn = terrainNoise.ForColumn(0.25, amps, ths, wx + ox, wz + oz);
        sb.Append("amps").Append(' ');
        foreach (var v in amps) sb.Append(v.ToString("R")).Append(' ');
        sb.Append('\n').Append("ths").Append(' ');
        foreach (var v in ths) sb.Append(v.ToString("R")).Append(' ');
        sb.Append('\n').Append("bounds ").Append(cn.BoundMin.ToString("R")).Append(' ').Append(cn.BoundMax.ToString("R")).Append('\n');
        for (int y = 98; y <= 116; y++)
        {
            double threshold = 0;
            for (int i = 0; i < weights.Length; i++)
            {
                if (weights[i] == 0f) continue;
                var variant = variants.GetValue(i);
                var ty = (float[])variant.GetType().GetField("TerrainYThresholds", flagsT).GetValue(variant);
                threshold += (double)(weights[i] * ty[y]);
            }
            double inv = -NewNormalizedSimplexFractalNoise.NoiseValueCurveInverse(threshold);
            sb.Append("y ").Append(y).Append(' ').Append(threshold.ToString("R")).Append(' ')
              .Append(cn.NoiseSign(y, inv).ToString("R")).Append('\n');
        }
        File.WriteAllText(Path.Combine(dir, "terrain_debug.txt"), sb.ToString());
        return;
            } catch (Exception e) { File.WriteAllText(Path.Combine(dir, "terrain_debug_error.txt"), e.ToString()); }
    }

    private void DumpChunk(string dir, string name, int cx, int cz)
    {
        var sb = new StringBuilder();
        var decorSb = new StringBuilder();
        bool dumpDecors = Environment.GetEnvironmentVariable("WGEN_DUMP_DECORS") != null;
        int bx = cx * 32;
        int bz = cz * 32;
        for (int y = 0; y < 256; y++)
            for (int z = 0; z < 32; z++)
                for (int x = 0; x < 32; x++)
                {
                    var bp = new BlockPos(bx + x, y, bz + z);
                    int solid = api.World.BlockAccessor.GetBlock(bp, 1).BlockId;
                    int fluid = api.World.BlockAccessor.GetBlock(bp, 2).BlockId;
                    if (solid != 0 || fluid != 0)
                        sb.Append(x).Append(' ').Append(y).Append(' ').Append(z).Append(' ').Append(solid).Append(' ').Append(fluid).Append('\n');
                    if (dumpDecors)
                    {
                        var decors = api.World.BlockAccessor.GetDecors(bp);
                        if (decors != null)
                            for (int face = 0; face < decors.Length; face++)
                            {
                                var dec = decors[face];
                                if (dec != null && dec.Id != 0)
                                    decorSb.Append(x).Append(' ').Append(y).Append(' ').Append(z)
                                           .Append(' ').Append(face).Append(' ').Append(dec.Code.Path).Append('\n');
                            }
                        var subs = api.World.BlockAccessor.GetSubDecors(bp);
                        if (subs != null)
                            foreach (var pair in subs)
                            {
                                if (pair.Value == null || pair.Value.Id == 0) continue;
                                decorSb.Append(x).Append(' ').Append(y).Append(' ').Append(z)
                                       .Append(' ').Append(pair.Key).Append(' ').Append(pair.Value.Code.Path).Append('\n');
                            }
                    }
                }
        File.WriteAllText(Path.Combine(dir, name), sb.ToString());
        if (dumpDecors)
        {
            string decorName = name.Replace(".tsv", "_decors.tsv");
            File.WriteAllText(Path.Combine(dir, decorName), decorSb.ToString());
        }
        if (Environment.GetEnvironmentVariable("WGEN_DUMP_BLOCK_ENTITIES") != null)
        {
            var beSb = new StringBuilder();
            for (int cy = 0; cy < 8; cy++)
            {
                var chunk = api.World.BlockAccessor.GetChunk(cx, cy, cz);
                if (chunk == null) continue;
                foreach (var pair in chunk.BlockEntities)
                {
                    var be = pair.Value;
                    beSb.Append(pair.Key.X).Append(' ').Append(pair.Key.Y).Append(' ').Append(pair.Key.Z)
                        .Append(' ').Append(be.GetType().Name).Append(' ')
                        .Append(be.Block?.Code?.Path ?? "").Append('\n');
                }
            }
            string beName = name.Replace(".tsv", "_blockentities.tsv");
            File.WriteAllText(Path.Combine(dir, beName), beSb.ToString());
        }
    }

    private void DumpBlockIds(string path)
    {
        var sb = new StringBuilder();
        foreach (var block in api.World.Blocks)
        {
            if (block == null) continue;
            var sides = block.SideSolid;
            sb.Append(block.BlockId).Append('\t')
              .Append(block.Code.Path).Append('\t')
              .Append((int)block.BlockMaterial).Append('\t')
              .Append(block.Fertility).Append('\t')
              .Append(block.RainPermeable ? 1 : 0).Append('\t')
              .Append(sides[BlockFacing.UP.Index] ? 1 : 0).Append('\t')
              .Append(block.Replaceable);
            for (int i = 0; i < 6; i++) sb.Append('\t').Append(sides[i] ? 1 : 0);
            sb.Append('\n');
        }
        File.WriteAllText(path, sb.ToString());
    }
}


public class WgenPatchProbe : ModSystem
{
    private ICoreServerAPI api;

    public override bool ShouldLoad(EnumAppSide side) => side == EnumAppSide.Server;
    public override double ExecuteOrder() => 0.98;

    public override void StartServerSide(ICoreServerAPI api)
    {
        this.api = api;
        api.Event.ServerRunPhase(EnumServerRunPhase.RunGame, Dump);
    }

    private void Dump()
    {
        string dir = Environment.GetEnvironmentVariable("WGEN_PATCH_DIR") ?? "/tmp/opencode/patchmaps";
        Directory.CreateDirectory(dir);
        var flags = BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Instance;
        var gv = api.ModLoader.GetModSystem<GenVegetationAndPatches>();
        var mapGens = (System.Collections.IDictionary)gv.GetType().GetField("blockPatchMapGens", flags).GetValue(gv);
        var lines = new System.Collections.Generic.List<string>();
        foreach (System.Collections.DictionaryEntry e in mapGens)
        {
            string code = e.Key.ToString();
            lines.Add(code + "\t" + code.GetHashCode());
        }
        File.WriteAllLines(Path.Combine(dir, "blockpatch_hashes.txt"), lines);

        File.WriteAllText(Path.Combine(dir, "worldseed.txt"), api.World.Seed.ToString());

        using (var fs = new FileStream(Path.Combine(dir, "regen_patchmaps.bin"), FileMode.Create, FileAccess.Write))
        using (var w = new BinaryWriter(fs))
        {
            w.Write((uint)mapGens.Count);
            foreach (System.Collections.DictionaryEntry e in mapGens)
            {
                string code = e.Key.ToString();
                int hash = code.GetHashCode();
                int seed = api.World.Seed + 112897 + hash;
                var layer = new MapLayerWobbled(seed, 2, 0.9f, TerraGenConfig.forestMapScale, 4000f, -2500);
                int[] data = layer.GenLayer(16000, 16000, 17, 17);
                byte[] codeBytes = Encoding.UTF8.GetBytes(code);
                w.Write((uint)codeBytes.Length);
                w.Write(codeBytes);
                w.Write((uint)seed);
                w.Write((uint)data.Length);
                foreach (int v in data) w.Write(v);
            }
        }

        var region = api.WorldManager.GetMapRegion(1000, 1000);
        using (var fs = new FileStream(Path.Combine(dir, "official_patchmaps.bin"), FileMode.Create, FileAccess.Write))
        using (var w = new BinaryWriter(fs))
        {
            w.Write((uint)region.BlockPatchMaps.Count);
            foreach (var pair in region.BlockPatchMaps)
            {
                byte[] code = Encoding.UTF8.GetBytes(pair.Key);
                w.Write((uint)code.Length);
                w.Write(code);
                var map = pair.Value;
                w.Write((uint)map.Size);
                w.Write((uint)map.TopLeftPadding);
                w.Write((uint)map.BottomRightPadding);
                w.Write((uint)map.Data.Length);
                foreach (int v in map.Data) w.Write(v);
            }
        }
        File.WriteAllText(Path.Combine(dir, "done.txt"), "ok\n");
    }
}

public class WgenOrderProbe : ModSystem
{
    private ICoreServerAPI api;
    private object writeLock = new object();

    public override bool ShouldLoad(EnumAppSide side) => side == EnumAppSide.Server;
    public override double ExecuteOrder() => 0.49;

    public override void StartServerSide(ICoreServerAPI api)
    {
        this.api = api;
        if (Environment.GetEnvironmentVariable("WGEN_ORDER_LOG") == null) return;
        api.Event.ChunkColumnGeneration(OnVeg, EnumWorldGenPass.Vegetation, "standard");
    }

    private void OnVeg(IChunkColumnGenerateRequest request)
    {
        string dir = Environment.GetEnvironmentVariable("WGEN_PROBE_DIR") ?? "/tmp/opencode/order";
        Directory.CreateDirectory(dir);
        lock (writeLock)
        {
            File.AppendAllText(Path.Combine(dir, "stage_order.log"),
                $"prevegetation\t{request.ChunkX},{request.ChunkZ}\n");
        }
    }
}


public class WgenPreStoryDump : ModSystem
{
    private ICoreServerAPI api;

    public override bool ShouldLoad(EnumAppSide side) => side == EnumAppSide.Server;
    public override double ExecuteOrder() => 0.1;

    public override void StartServerSide(ICoreServerAPI api)
    {
        this.api = api;
        if (Environment.GetEnvironmentVariable("WGEN_PRE_STORY_DIR") == null) return;
        api.Event.ChunkColumnGeneration(OnChunkColumnGen, EnumWorldGenPass.Vegetation, "standard");
    }

    private void OnChunkColumnGen(IChunkColumnGenerateRequest request)
    {
        string spec = Environment.GetEnvironmentVariable("WGEN_PRE_STORY_CHUNKS");
        if (spec == null) return;
        string[] parts = spec.Split(',');
        int cx = int.Parse(parts[0]);
        int cz = int.Parse(parts[1]);
        int r = parts.Length > 2 ? int.Parse(parts[2]) : 0;
        int chunkX = request.ChunkX;
        int chunkZ = request.ChunkZ;
        if (chunkX < cx - r || chunkX > cx + r || chunkZ < cz - r || chunkZ > cz + r) return;
        string dir = Environment.GetEnvironmentVariable("WGEN_PRE_STORY_DIR");
        Directory.CreateDirectory(dir);
        var sb = new StringBuilder();
        for (int y = 0; y < 256; y++)
        {
            int cy = y / 32;
            int ly = y % 32;
            if (cy >= request.Chunks.Length) continue;
            for (int z = 0; z < 32; z++)
                for (int x = 0; x < 32; x++)
                {
                    int index = (ly * 32 + z) * 32 + x;
                    int solid = request.Chunks[cy].Data.GetBlockIdUnsafe(index);
                    int fluid = request.Chunks[cy].Data.GetFluid(index);
                    if (solid != 0 || fluid != 0)
                        sb.Append(x).Append(' ').Append(y).Append(' ').Append(z).Append(' ').Append(solid).Append(' ').Append(fluid).Append('\n');
                }
        }
        File.WriteAllText(Path.Combine(dir, $"pre_{chunkX}_{chunkZ}.tsv"), sb.ToString());
    }
}
