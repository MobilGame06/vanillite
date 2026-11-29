// Copyright Hannes Thöne. Licensed under the Apache License, Version 2.0.
package dev.soulshale.extractor.golden;

import java.io.IOException;
import java.net.Proxy;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import net.minecraft.SystemReport;
import net.minecraft.commands.Commands;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderGetter;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.HolderSet;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.Services;
import net.minecraft.server.TickTask;
import net.minecraft.server.WorldLoader;
import net.minecraft.server.WorldStem;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.server.level.progress.LoggingLevelLoadListener;
import net.minecraft.server.notifications.EmptyNotificationService;
import net.minecraft.server.notifications.NotificationManager;
import net.minecraft.server.packs.repository.PackRepository;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.permissions.LevelBasedPermissionSet;
import net.minecraft.server.permissions.PermissionSet;
import net.minecraft.server.players.NameAndId;
import net.minecraft.server.players.PlayerList;
import net.minecraft.server.players.UserNameToIdResolver;
import net.minecraft.util.Util;
import net.minecraft.util.datafix.DataFixers;
import net.minecraft.util.debugchart.LocalSampleLogger;
import net.minecraft.util.debugchart.SampleLogger;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.LevelSettings;
import net.minecraft.world.level.WorldDataConfiguration;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.world.level.levelgen.FlatLevelSource;
import net.minecraft.world.level.levelgen.WorldDimensions;
import net.minecraft.world.level.levelgen.WorldGenSettings;
import net.minecraft.world.level.levelgen.WorldOptions;
import net.minecraft.world.level.levelgen.flat.FlatLayerInfo;
import net.minecraft.world.level.levelgen.flat.FlatLevelGeneratorSettings;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import net.minecraft.world.level.storage.LevelDataAndDimensions;
import net.minecraft.world.level.storage.LevelStorageSource;
import net.minecraft.world.level.storage.PrimaryLevelData;

/**
 * A Vanilla server in this process for parity recordings: no network, no server thread, no tick
 * loop. The caller steps ticks with {@link #step()}.
 *
 * <p>Unlike {@code GameTestServer.create}, which turns on experimental features, the world uses
 * Vanilla's default data configuration (the {@code vanilla} pack and its features only). The
 * overworld is flat with the given layers and biome and without structures, features or lakes.
 */
public final class ParityServer extends MinecraftServer {
  /** A flat layer: block id and thickness. */
  public record Layer(String block, int height) {}

  /** A chunk coordinate far outside every scenario. */
  private static final int UNLOADED_CHUNK = 1_000_000;

  private final LocalSampleLogger sampleLogger = new LocalSampleLogger(1);

  /** No name cache: scenario players are not remembered. */
  private static final class NoNames implements UserNameToIdResolver {
    @Override
    public void add(NameAndId entry) {}

    @Override
    public Optional<NameAndId> get(String name) {
      return Optional.empty();
    }

    @Override
    public Optional<NameAndId> get(java.util.UUID id) {
      return Optional.empty();
    }

    @Override
    public void resolveOfflineUsers(boolean offline) {}

    @Override
    public void save() {}
  }

  /** Runs every queued task at once, also those Vanilla holds back for a few ticks. */
  private boolean runEveryTask;

  private ParityServer(
      Thread thread,
      LevelStorageSource.LevelStorageAccess access,
      PackRepository packs,
      WorldStem stem) {
    super(
        thread,
        access,
        packs,
        stem,
        // No initial rules: they would overwrite the world's saved `game_rules.dat` (a fresh
        // world gets the defaults either way; `world.level`, #398).
        Optional.empty(),
        Proxy.NO_PROXY,
        DataFixers.getDataFixer(),
        new Services(null, null, null, new NoNames(), null),
        LoggingLevelLoadListener.forDedicatedServer(),
        false,
        new NotificationManager());
  }

  /**
   * Loads the Vanilla data pack and the world (seed, flat layers bottom up, biome) into a fresh
   * directory under {@code dir}, on the calling thread. Without layers the overworld is
   * Vanilla's normal generation.
   */
  public static ParityServer start(Path dir, long seed, List<Layer> layers, String biome)
      throws Exception {
    return start(dir, seed, layers, biome, false);
  }

  /**
   * Like {@link #start(Path, long, List, String)}; with {@code flatOthers} the Nether and the End
   * are flat too ({@link #NETHER_LAYERS}, {@link #END_LAYERS}), for scenarios across dimensions.
   */
  public static ParityServer start(
      Path dir, long seed, List<Layer> layers, String biome, boolean flatOthers) throws Exception {
    return start(dir, seed, layers, biome, flatOthers, null);
  }

  /**
   * Like {@link #start(Path, long, List, String, boolean)}; {@code datapack} (a folder) is copied
   * into the world's {@code datapacks/} first, so it is found and enabled like a new pack and its
   * dimensions load.
   */
  public static ParityServer start(
      Path dir, long seed, List<Layer> layers, String biome, boolean flatOthers, Path datapack)
      throws Exception {
    return start(dir, seed, layers, biome, flatOthers, datapack, false);
  }

  /**
   * Like {@link #start(Path, long, List, String, boolean, Path)}; with {@code normalEnd} the End
   * generates like a new Vanilla world even with {@code flatOthers}.
   */
  public static ParityServer start(
      Path dir,
      long seed,
      List<Layer> layers,
      String biome,
      boolean flatOthers,
      Path datapack,
      boolean normalEnd)
      throws Exception {
    return start(dir, seed, layers, biome, flatOthers, datapack, normalEnd, List.of());
  }

  /**
   * Like {@link #start(Path, long, List, String, boolean, Path, boolean)}; {@code features} are
   * experimental feature flags ({@code minecraft:minecart_improvements}) the new world has
   * besides the default ones, with their feature packs enabled.
   */
  public static ParityServer start(
      Path dir,
      long seed,
      List<Layer> layers,
      String biome,
      boolean flatOthers,
      Path datapack,
      boolean normalEnd,
      List<String> features)
      throws Exception {
    Files.createDirectories(dir);
    LevelStorageSource.LevelStorageAccess access =
        LevelStorageSource.createDefault(dir).validateAndCreateAccess("world");
    if (datapack != null) {
      Path target =
          access
              .getLevelPath(net.minecraft.world.level.storage.LevelResource.DATAPACK_DIR)
              .resolve(datapack.getFileName().toString());
      try (var files = Files.walk(datapack)) {
        for (Path from : (Iterable<Path>) files::iterator) {
          Path to = target.resolve(datapack.relativize(from).toString());
          if (Files.isDirectory(from)) {
            Files.createDirectories(to);
          } else {
            Files.copy(from, to);
          }
        }
      }
    }
    PackRepository packs = ServerPacksSource.createPackRepository(access);
    packs.reload();
    WorldStem stem = loadStem(packs, seed, layers, biome, flatOthers, normalEnd, features);
    ParityServer server = new ParityServer(Thread.currentThread(), access, packs, stem);
    if (!server.initServer()) {
      throw new IllegalStateException("parity server failed to start");
    }
    return server;
  }

  /** The Vanilla data pack and world settings, loaded like {@code WorldLoader} does at start. */
  public static WorldStem loadStem(
      PackRepository packs, long seed, List<Layer> layers, String biome) throws Exception {
    return loadStem(packs, seed, layers, biome, false, false, List.of());
  }

  /** The Nether of the scenarios: bedrock and netherrack up to y 3. */
  public static final List<Layer> NETHER_LAYERS =
      List.of(new Layer("minecraft:bedrock", 1), new Layer("minecraft:netherrack", 3));

  /** The End of the scenarios: bedrock and end stone up to y 3. */
  public static final List<Layer> END_LAYERS =
      List.of(new Layer("minecraft:bedrock", 1), new Layer("minecraft:end_stone", 3));

  private static WorldStem loadStem(
      PackRepository packs,
      long seed,
      List<Layer> layers,
      String biome,
      boolean flatOthers,
      boolean normalEnd,
      List<String> features)
      throws Exception {
    WorldDataConfiguration config = WorldDataConfiguration.DEFAULT;
    if (!features.isEmpty()) {
      // The feature packs (named like their flag) and the flags, like a world created with
      // the experiments switched on.
      List<String> enabled = new ArrayList<>(config.dataPacks().getEnabled());
      List<Identifier> flags = new ArrayList<>();
      for (String feature : features) {
        Identifier id = Identifier.parse(feature);
        enabled.add(id.getPath());
        flags.add(id);
      }
      config =
          new WorldDataConfiguration(
              new net.minecraft.world.level.DataPackConfig(enabled, List.of()),
              config
                  .enabledFeatures()
                  .join(
                      net.minecraft.world.flag.FeatureFlags.REGISTRY.fromNames(
                          flags,
                          unknown -> {
                            throw new IllegalArgumentException("unknown feature " + unknown);
                          })));
    }
    LevelSettings settings =
        new LevelSettings(
            "Parity", GameType.CREATIVE, LevelSettings.DifficultySettings.DEFAULT, false, config);
    WorldLoader.InitConfig init =
        new WorldLoader.InitConfig(
            new WorldLoader.PackConfig(packs, config, false, true),
            Commands.CommandSelection.DEDICATED,
            LevelBasedPermissionSet.OWNER);
    WorldOptions options = new WorldOptions(seed, false, false);
    return Util.<WorldStem>blockUntilDone(
            (Executor executor) ->
                WorldLoader.load(
                    init,
                    ctx -> {
                      HolderLookup.Provider lookup = ctx.datapackWorldRegistries();
                      WorldDimensions normal = WorldPresets.createNormalWorldDimensions(lookup);
                      WorldDimensions dimensions =
                          layers == null
                              ? normal
                              : normal.replaceOverworldGenerator(
                                  lookup, new FlatLevelSource(flat(lookup, layers, biome)));
                      if (flatOthers) {
                        java.util.Map<ResourceKey<LevelStem>, LevelStem> stems =
                            new java.util.LinkedHashMap<>(dimensions.dimensions());
                        stems.put(
                            LevelStem.NETHER,
                            new LevelStem(
                                stems.get(LevelStem.NETHER).type(),
                                new FlatLevelSource(
                                    flat(lookup, NETHER_LAYERS, "minecraft:nether_wastes"))));
                        if (!normalEnd) {
                          stems.put(
                              LevelStem.END,
                              new LevelStem(
                                  stems.get(LevelStem.END).type(),
                                  new FlatLevelSource(
                                      flat(lookup, END_LAYERS, "minecraft:the_end"))));
                        }
                        dimensions = new WorldDimensions(stems);
                      }
                      // The data packs' dimensions, like `Main.createNewWorldData`.
                      WorldDimensions.Complete complete =
                          dimensions.bake(
                              ctx.datapackDimensions().lookupOrThrow(Registries.LEVEL_STEM));
                      PrimaryLevelData data =
                          new PrimaryLevelData(
                              settings, complete.specialWorldProperty(), complete.lifecycle());
                      return new WorldLoader.DataLoadOutput<>(
                          new LevelDataAndDimensions.WorldDataAndGenSettings(
                              data, new WorldGenSettings(options, dimensions)),
                          complete.dimensionsRegistryAccess());
                    },
                    WorldStem::new,
                    Util.backgroundExecutor(),
                    executor))
        .get();
  }

  private static FlatLevelGeneratorSettings flat(
      HolderLookup.Provider lookup, List<Layer> layers, String biome) {
    HolderGetter<Biome> biomes = lookup.lookupOrThrow(Registries.BIOME);
    Holder<Biome> holder =
        biomes.getOrThrow(ResourceKey.create(Registries.BIOME, Identifier.parse(biome)));
    List<FlatLayerInfo> infos = new ArrayList<>();
    for (Layer layer : layers) {
      infos.add(
          new FlatLayerInfo(
              layer.height(), BuiltInRegistries.BLOCK.getValue(Identifier.parse(layer.block()))));
    }
    return FlatLevelGeneratorSettings.getDefault(
            biomes,
            lookup.lookupOrThrow(Registries.STRUCTURE_SET),
            lookup.lookupOrThrow(Registries.PLACED_FEATURE))
        .withBiomeAndLayers(infos, Optional.of(HolderSet.direct()), holder);
  }

  /**
   * One full server tick, then the tasks the tick loop runs while it waits for the next one
   * (server tasks and the main thread tasks of the chunk system), as if there was time left.
   */
  public void step() {
    tickServer(() -> true);
    drainTasks();
  }

  /**
   * Runs the light engines until nothing is left to do.
   *
   * <p>Vanilla updates light on another thread, which the tick loop starts while it waits for the
   * next tick ({@code ServerChunkCache.pollTask}): on a server with time left the light is
   * settled when a tick starts. A recording does not wait between ticks, so it waits for that
   * thread here instead of racing it.
   */
  public void settleLight() {
    for (ServerLevel level : getAllLevels()) {
      ThreadedLevelLightEngine engine = level.getChunkSource().getLightEngine();
      do {
        // A task of a chunk that is not loaded has the last priority: it runs after all others.
        CompletableFuture<?> idle = engine.waitForPendingTasks(UNLOADED_CHUNK, UNLOADED_CHUNK);
        while (!idle.isDone()) {
          engine.tryScheduleUpdate();
          Thread.onSpinWait();
        }
      } while (engine.hasLightWork());
    }
  }

  /** Runs pending server and chunk tasks until none is left. */
  public void drainTasks() {
    boolean ran = true;
    while (ran) {
      runAllTasks();
      ran = false;
      for (ServerLevel level : getAllLevels()) {
        while (level.getChunkSource().pollTask()) {
          ran = true;
        }
      }
    }
  }

  /**
   * Like {@link #drainTasks()}, but also runs the tasks Vanilla holds back until a few ticks
   * passed (a running server runs them while it waits for the next tick); for running the chunk
   * system and entity loading without a game tick.
   */
  public void drainEveryTask() {
    runEveryTask = true;
    try {
      drainTasks();
    } finally {
      runEveryTask = false;
    }
  }

  /**
   * The levels in a fixed order: overworld, Nether, End, then the others by name. Vanilla creates
   * them in the order of the dimension registry's hash map, which changes from run to run (the
   * keys hash by identity): it decides the dimension list of the login packet and the order the
   * levels tick in.
   */
  @Override
  protected void createLevels() {
    super.createLevels();
    try {
      java.lang.reflect.Field f = MinecraftServer.class.getDeclaredField("levels");
      f.setAccessible(true);
      @SuppressWarnings("unchecked")
      java.util.Map<ResourceKey<net.minecraft.world.level.Level>, ServerLevel> levels =
          (java.util.Map<ResourceKey<net.minecraft.world.level.Level>, ServerLevel>) f.get(this);
      List<ResourceKey<net.minecraft.world.level.Level>> builtIn =
          List.of(
              net.minecraft.world.level.Level.OVERWORLD,
              net.minecraft.world.level.Level.NETHER,
              net.minecraft.world.level.Level.END);
      List<java.util.Map.Entry<ResourceKey<net.minecraft.world.level.Level>, ServerLevel>> sorted =
          new java.util.ArrayList<>(levels.entrySet());
      sorted.sort(
          java.util.Comparator.<java.util.Map.Entry<ResourceKey<net.minecraft.world.level.Level>, ServerLevel>>comparingInt(
                  e -> builtIn.contains(e.getKey()) ? builtIn.indexOf(e.getKey()) : builtIn.size())
              .thenComparing(e -> e.getKey().identifier().toString()));
      levels.clear();
      for (java.util.Map.Entry<ResourceKey<net.minecraft.world.level.Level>, ServerLevel> e : sorted) {
        levels.put(e.getKey(), e.getValue());
      }
    } catch (ReflectiveOperationException e) {
      throw new IllegalStateException(e);
    }
  }

  @Override
  protected boolean shouldRun(TickTask task) {
    return runEveryTask || super.shouldRun(task);
  }

  /** Stops the server: saves and unlocks the world directory. */
  public void shutdown() {
    stopServer();
  }

  /** Runs a command as the server, e.g. {@code gamerule random_tick_speed 0}. */
  public void command(String command) {
    getCommands().performPrefixedCommand(createCommandSourceStack(), command);
  }

  public ServerLevel level() {
    return overworld();
  }

  /** The level of a dimension id, e.g. {@code minecraft:the_nether}. */
  public ServerLevel level(String dimension) {
    ServerLevel level =
        getLevel(ResourceKey.create(Registries.DIMENSION, Identifier.parse(dimension)));
    if (level == null) {
      throw new IllegalArgumentException("unknown dimension " + dimension);
    }
    return level;
  }

  @Override
  protected boolean initServer() throws IOException {
    setPlayerList(
        new PlayerList(this, registries(), playerDataStorage, new EmptyNotificationService()) {});
    loadLevel();
    return true;
  }

  @Override
  protected SampleLogger getTickTimeLogger() {
    return sampleLogger;
  }

  @Override
  public boolean isTickTimeLoggingEnabled() {
    return false;
  }

  @Override
  public SystemReport fillServerSystemReport(SystemReport report) {
    return report;
  }

  @Override
  public LevelBasedPermissionSet operatorUserPermissions() {
    return LevelBasedPermissionSet.OWNER;
  }

  @Override
  public PermissionSet getFunctionCompilationPermissions() {
    return LevelBasedPermissionSet.OWNER;
  }

  @Override
  public boolean shouldRconBroadcast() {
    return false;
  }

  @Override
  public boolean isDedicatedServer() {
    return false;
  }

  @Override
  public int getRateLimitPacketsPerSecond() {
    return 0;
  }

  @Override
  public int getCommandSpamThresholdSeconds() {
    return 0;
  }

  @Override
  public int getChatSpamThresholdSeconds() {
    return 0;
  }

  @Override
  public boolean useNativeTransport() {
    return false;
  }

  @Override
  public boolean isPublished() {
    return false;
  }

  @Override
  public boolean shouldInformAdmins() {
    return false;
  }

  @Override
  public int getMaxPlayers() {
    return 0;
  }

  @Override
  public boolean isSingleplayerOwner(NameAndId player) {
    return false;
  }
}
