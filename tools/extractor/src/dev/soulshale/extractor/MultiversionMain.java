// Copyright Hannes Thöne. Licensed under the Apache License, Version 2.0.
package dev.vanillite.extractor;

import com.google.gson.Gson;
import com.google.gson.GsonBuilder;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import java.io.IOException;
import java.io.Writer;
import it.unimi.dsi.fastutil.objects.Object2IntMap;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.lang.reflect.Modifier;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Locale;
import java.util.function.Function;
import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.network.syncher.EntityDataAccessor;
import net.minecraft.network.syncher.EntityDataSerializer;
import net.minecraft.network.syncher.EntityDataSerializers;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.EntityType;

/**
 * The extractor subset the multi-version data needs ({@code cargo xtask multiversion add}): entity
 * type facts, the synchronised registries, the packet shapes and the packet ids, in the files and
 * shapes of the full extractor and the data generator. What changed between versions is read by
 * reflection, so it compiles against every version from 1.20 on (older jars are remapped with
 * Mojang's mappings first) and also runs where the full extractor does not compile.
 *
 * <p>Usage: {@code java -cp <classes>:<server jar>:<libraries>
 * dev.vanillite.extractor.MultiversionMain <out>}
 */
public final class MultiversionMain {
  private static final Gson GSON = new GsonBuilder().disableHtmlEscaping().create();

  private MultiversionMain() {}

  public static void main(String[] args) throws Exception {
    if (args.length != 1) {
      System.err.println("usage: MultiversionMain <output directory>");
      System.exit(2);
    }
    Path out = Path.of(args[0]);
    Files.createDirectories(out);
    SharedConstants.tryDetectVersion();
    Bootstrap.bootStrap();
    write(out.resolve("entities.json"), entities());
    write(out.resolve("registries.json"), registries());
    write(out.resolve("packet_fields.json"), Packets.extract());
    write(out.resolve("packets.json"), packetIds());
    write(out.resolve("entity_data.json"), entityData());
    System.out.println("extractor: wrote " + out.toAbsolutePath());
  }

  private static JsonObject entities() throws Exception {
    JsonArray types = new JsonArray();
    for (int id = 0; id < BuiltInRegistries.ENTITY_TYPE.size(); id++) {
      EntityType<?> t = BuiltInRegistries.ENTITY_TYPE.byId(id);
      Object d = t.getDimensions();
      float width = (Float) member(d, "width");
      float height = (Float) member(d, "height");
      // Before 1.20.5 the eye height is the entity's; most use Vanilla's default of 0.85.
      Object eye = member(d, "eyeHeight");
      JsonObject o = new JsonObject();
      o.addProperty("name", BuiltInRegistries.ENTITY_TYPE.getKey(t).toString());
      o.addProperty("category", t.getCategory().getName());
      o.addProperty("width", width);
      o.addProperty("height", height);
      o.addProperty("eye_height", eye != null ? (Float) eye : height * 0.85f);
      types.add(o);
    }
    JsonObject root = new JsonObject();
    root.add("entity_types", types);
    return root;
  }

  /**
   * A record component, getter or field of {@code o} ({@code width()}, {@code getWidth()} or
   * {@code width}); {@code null} if it has none.
   */
  static Object member(Object o, String name) throws Exception {
    String getter = "get" + Character.toUpperCase(name.charAt(0)) + name.substring(1);
    for (String m : new String[] {name, getter}) {
      try {
        Method method = o.getClass().getMethod(m);
        method.setAccessible(true);
        return method.invoke(o);
      } catch (NoSuchMethodException ignored) {
        // Not this one.
      }
    }
    for (Class<?> k = o.getClass(); k != null; k = k.getSuperclass()) {
      try {
        Field f = k.getDeclaredField(name);
        f.setAccessible(true);
        return f.get(o);
      } catch (NoSuchFieldException ignored) {
        // Not declared here.
      }
    }
    return null;
  }

  @SuppressWarnings("unchecked")
  private static JsonObject registries() throws Exception {
    JsonArray a = new JsonArray();
    // `RegistryDataLoader.SYNCHRONIZED_REGISTRIES` from 1.20.5, the networkable registries of
    // `RegistrySynchronization` before.
    List<Object> keys = new java.util.ArrayList<>();
    try {
      for (Object d : (List<Object>) RegistryDataLoader.class.getField("SYNCHRONIZED_REGISTRIES").get(null)) {
        keys.add(member(d, "key"));
      }
    } catch (NoSuchFieldException e) {
      Field f = Class.forName("net.minecraft.core.RegistrySynchronization").getDeclaredField("NETWORKABLE_REGISTRIES");
      f.setAccessible(true);
      keys.addAll(((Map<Object, Object>) f.get(null)).keySet());
    }
    for (Object key : keys) {
      // `location()` until 1.21.10, `identifier()` from 1.21.11.
      Method m;
      try {
        m = key.getClass().getMethod("identifier");
      } catch (NoSuchMethodException e) {
        m = key.getClass().getMethod("location");
      }
      a.add(m.invoke(key).toString());
    }
    JsonObject root = new JsonObject();
    root.add("synchronized", a);
    return root;
  }

  /**
   * Entity data layouts: the serializers by id and, per entity type, its data items {@code [index,
   * serializer, field]} (the static {@code EntityDataAccessor} fields of its class hierarchy).
   *
   * <p>An entity type's class is found by calling its factory without a level: the constructor
   * either succeeds or fails inside the class's constructor, which the stack trace names.
   */
  static JsonObject entityData() throws Exception {
    Map<Object, String> serializerNames = new HashMap<>();
    for (Field f : EntityDataSerializers.class.getDeclaredFields()) {
      if (Modifier.isStatic(f.getModifiers()) && EntityDataSerializer.class.isAssignableFrom(f.getType())) {
        f.setAccessible(true);
        serializerNames.put(f.get(null), f.getName().toLowerCase(Locale.ROOT));
      }
    }
    JsonArray serializers = new JsonArray();
    for (int id = 0; ; id++) {
      EntityDataSerializer<?> s = EntityDataSerializers.getSerializer(id);
      if (s == null) {
        break;
      }
      serializers.add(serializerNames.getOrDefault(s, "unknown_" + id));
    }
    JsonObject types = new JsonObject();
    for (int id = 0; id < BuiltInRegistries.ENTITY_TYPE.size(); id++) {
      EntityType<?> t = BuiltInRegistries.ENTITY_TYPE.byId(id);
      String name = BuiltInRegistries.ENTITY_TYPE.getKey(t).toString();
      Class<?> c = entityClass(t, name);
      JsonArray items = new JsonArray();
      if (c != null) {
        java.util.TreeMap<Integer, JsonArray> byIndex = new java.util.TreeMap<>();
        for (Class<?> k = c; k != null && k != Object.class; k = k.getSuperclass()) {
          for (Field f : k.getDeclaredFields()) {
            if (!Modifier.isStatic(f.getModifiers()) || f.getType() != EntityDataAccessor.class) {
              continue;
            }
            f.setAccessible(true);
            Object a = f.get(null);
            int index = (Integer) member(a, "id");
            JsonArray item = new JsonArray();
            item.add(index);
            item.add(serializerNames.getOrDefault(member(a, "serializer"), "unknown"));
            item.add(k.getSimpleName() + "." + f.getName());
            byIndex.putIfAbsent(index, item);
          }
        }
        byIndex.values().forEach(items::add);
      }
      types.add(name, items);
    }
    JsonObject root = new JsonObject();
    root.add("serializers", serializers);
    root.add("types", types);
    return root;
  }

  private static Class<?> entityClass(EntityType<?> t, String name) {
    if (name.equals("minecraft:player")) {
      return net.minecraft.world.entity.player.Player.class;
    }
    try {
      Field f = EntityType.class.getDeclaredField("factory");
      f.setAccessible(true);
      Object factory = f.get(t);
      Method create = null;
      for (Method m : factory.getClass().getMethods()) {
        if (m.getName().equals("create") && m.getParameterCount() == 2) {
          create = m;
        }
      }
      create.setAccessible(true);
      Object e = create.invoke(factory, t, null);
      if (e != null) {
        return e.getClass();
      }
    } catch (Throwable thrown) {
      Throwable e = thrown instanceof java.lang.reflect.InvocationTargetException ite && ite.getCause() != null ? ite.getCause() : thrown;
      StackTraceElement[] trace = e.getStackTrace();
      // The outermost entity constructor below this method is the type's class.
      for (int i = trace.length - 1; i >= 0; i--) {
        if (trace[i].getMethodName().equals("<init>")) {
          try {
            Class<?> c = Class.forName(trace[i].getClassName());
            if (net.minecraft.world.entity.Entity.class.isAssignableFrom(c)) {
              return c;
            }
          } catch (ClassNotFoundException ignored) {
            // Not an entity class.
          }
        }
      }
    }
    for (String candidate : FACTORYLESS) {
      if (candidate.startsWith(name + "=")) {
        try {
          return Class.forName(candidate.substring(candidate.indexOf('=') + 1));
        } catch (ClassNotFoundException ignored) {
          // Moved in this version.
        }
      }
    }
    System.err.println("extractor: no class for " + name);
    return null;
  }

  /** Entity types without a factory. */
  private static final String[] FACTORYLESS = {
    "minecraft:fishing_bobber=net.minecraft.world.entity.projectile.FishingHook",
    "minecraft:fishing_bobber=net.minecraft.world.entity.projectile.fishing.FishingHook",
  };

  private static final String[] PROTOCOLS = {
    "handshake.HandshakeProtocols",
    "status.StatusProtocols",
    "login.LoginProtocols",
    "configuration.ConfigurationProtocols",
    "game.GameProtocols",
  };

  /**
   * Packet ids in the shape of the data generator's packet report, which versions before 1.21
   * lack: {@code {state: {flow: {name: {protocol_id}}}}}.
   */
  private static JsonObject packetIds() throws Exception {
    try {
      Class.forName("net.minecraft.network.ProtocolInfo");
    } catch (ClassNotFoundException e) {
      return legacyPacketIds();
    }
    JsonObject root = new JsonObject();
    for (String holder : PROTOCOLS) {
      Class<?> c = Class.forName("net.minecraft.network.protocol." + holder);
      Class<?> protocolInfo = Class.forName("net.minecraft.network.ProtocolInfo");
      for (Field f : c.getDeclaredFields()) {
        if (!Modifier.isStatic(f.getModifiers()) || !Modifier.isPublic(f.getModifiers())) {
          continue;
        }
        Object info = f.get(null);
        if (!protocolInfo.isInstance(info)) {
          info = bind(info);
        }
        if (!protocolInfo.isInstance(info)) {
          continue;
        }
        @SuppressWarnings("unchecked")
        Object2IntMap<Object> ids = (Object2IntMap<Object>) find(member(info, "codec"), 0);
        if (ids == null) {
          throw new IllegalStateException("no packet ids in " + holder + "." + f.getName());
        }
        String state = member(member(info, "id"), "id").toString();
        String flow = ((Enum<?>) member(info, "flow")).name().toLowerCase(Locale.ROOT);
        JsonObject s = root.has(state) ? root.getAsJsonObject(state) : new JsonObject();
        root.add(state, s);
        JsonObject packets = new JsonObject();
        for (Object2IntMap.Entry<Object> e : ids.object2IntEntrySet()) {
          JsonObject o = new JsonObject();
          o.addProperty("protocol_id", e.getIntValue());
          packets.add(member(e.getKey(), "id").toString(), o);
        }
        s.add(flow, packets);
      }
    }
    return root;
  }

  /**
   * Packet ids before 1.20.5, where packets are registered by class in {@code
   * ConnectionProtocol}: the name is the one 1.20.5 gave the class ({@code
   * ClientboundAddEntityPacket} → {@code minecraft:add_entity}).
   */
  @SuppressWarnings("unchecked")
  private static JsonObject legacyPacketIds() throws Exception {
    JsonObject root = new JsonObject();
    Class<?> protocols = Class.forName("net.minecraft.network.ConnectionProtocol");
    for (Object protocol : protocols.getEnumConstants()) {
      String state = ((Enum<?>) protocol).name().toLowerCase(Locale.ROOT);
      if (state.equals("handshaking")) {
        state = "handshake";
      }
      Field flowsField = protocols.getDeclaredField("flows");
      flowsField.setAccessible(true);
      JsonObject s = new JsonObject();
      for (Map.Entry<Object, Object> flow : ((Map<Object, Object>) flowsField.get(protocol)).entrySet()) {
        Object set = flow.getValue();
        Object inner = member(set, "packetSet");
        if (inner != null) {
          set = inner;
        }
        Object2IntMap<Class<?>> ids = (Object2IntMap<Class<?>>) member(set, "classToId");
        JsonObject packets = new JsonObject();
        for (Object2IntMap.Entry<Class<?>> e : ids.object2IntEntrySet()) {
          JsonObject o = new JsonObject();
          o.addProperty("protocol_id", e.getIntValue());
          packets.add(legacyName(e.getKey()), o);
        }
        s.add(((Enum<?>) flow.getKey()).name().toLowerCase(Locale.ROOT), packets);
      }
      root.add(state, s);
    }
    return root;
  }

  /** {@code ClientboundMoveEntityPacket$Pos} → {@code minecraft:move_entity_pos}. */
  private static String legacyName(Class<?> c) {
    String name = c.getName().substring(c.getName().lastIndexOf('.') + 1);
    if (name.equals("ClientIntentionPacket")) {
      return "minecraft:intention";
    }
    String[] parts = name.split("\\$");
    String base = parts[0].replaceFirst("^(Clientbound|Serverbound)", "").replaceFirst("Packet$", "");
    StringBuilder b = new StringBuilder(base);
    for (int i = 1; i < parts.length; i++) {
      b.append(parts[i]);
    }
    return "minecraft:" + b.toString().replaceAll("(?<!^)(?=[A-Z])", "_").toLowerCase(Locale.ROOT);
  }

  /** Binds an unbound protocol; its buffer decorator is never called. */
  private static Object bind(Object unbound) throws Exception {
    for (Method m : unbound.getClass().getMethods()) {
      if (m.getName().equals("bind")) {
        Object[] args = new Object[m.getParameterCount()];
        Class<?>[] types = m.getParameterTypes();
        for (int i = 0; i < args.length; i++) {
          args[i] = types[i] == Function.class ? (Function<Object, Object>) b -> b : null;
        }
        m.setAccessible(true);
        return m.invoke(unbound, args);
      }
    }
    return null;
  }

  /** The packet id map of a dispatch codec, possibly wrapped. */
  private static Object find(Object codec, int depth) throws Exception {
    if (codec == null || depth > 3) {
      return null;
    }
    for (Class<?> k = codec.getClass(); k != null && k != Object.class; k = k.getSuperclass()) {
      for (Field f : k.getDeclaredFields()) {
        if (Modifier.isStatic(f.getModifiers()) || f.getType().isPrimitive()) {
          continue;
        }
        f.setAccessible(true);
        Object v = f.get(codec);
        if (v instanceof Object2IntMap<?> && k.getSimpleName().equals("IdDispatchCodec")) {
          return v;
        }
        if (v != null && v.getClass().getName().startsWith("net.minecraft")) {
          Object found = find(v, depth + 1);
          if (found != null) {
            return found;
          }
        }
      }
    }
    return null;
  }

  private static void write(Path file, JsonElement json) throws IOException {
    try (Writer w = Files.newBufferedWriter(file, StandardCharsets.UTF_8)) {
      GSON.toJson(json, w);
    }
  }
}
