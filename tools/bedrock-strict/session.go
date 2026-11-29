package main

import (
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"time"

	"github.com/go-gl/mathgl/mgl32"
	"github.com/sandertv/gophertunnel/minecraft"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

// Container ids of item stack requests (FullContainerName.ContainerID).
const (
	containerHotbar        = 28
	containerInventory     = 29
	containerCreatedOutput = 60
	containerLevelEntity   = 7
)

// headTextures is the profile `textures` value of a player head (a skin on Mojang's texture server).
const headTextures = "eyJ0ZXh0dXJlcyI6IHsiU0tJTiI6IHsidXJsIjogImh0dHA6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1cmUvMWE0YWY3MTg0NTVkNGFhYjUyOGU3YTYxZjg2ZmEyNWU2YTM2OWQxNzY4ZGNiMTNmN2RmMzE5YTcxM2ViODEwYiJ9fX0="

// session plays a whole session against the server: every step waits for the server's answer and
// records a problem when it does not come.
type session struct {
	conn   *minecraft.Conn
	p      *problems
	data   minecraft.GameData
	name   string
	in     <-chan packet.Packet
	ticker *time.Ticker
	counts map[string]int

	pos      mgl32.Vec3
	tick     uint64
	walking  bool
	step     mgl32.Vec3
	walked   int
	hotbar   map[byte]protocol.ItemInstance // inventory slots 0-35, the hotbar first
	items    map[string]int32
	recipes  []protocol.ShapelessRecipe
	request  int32
	closed   bool
	gameMode int32
	dead     bool
	// moved counts the server's corrections of the own position (move_player).
	moved int
	// formCommand and formExpect: the plugin form step (-form-command, -form-expect).
	formCommand, formExpect string
	// once: input flags for the next player_auth_input only.
	once []int
}

func newSession(conn *minecraft.Conn, p *problems, name string, in <-chan packet.Packet) *session {
	data := conn.GameData()
	s := &session{
		conn: conn, p: p, data: data, name: name, in: in,
		ticker: time.NewTicker(50 * time.Millisecond),
		counts: map[string]int{}, pos: data.PlayerPosition, step: mgl32.Vec3{0.1, 0, 0},
		hotbar: map[byte]protocol.ItemInstance{}, items: map[string]int32{},
		request: -1, gameMode: data.PlayerGameMode,
	}
	for _, it := range data.Items {
		s.items[it.Name] = int32(it.RuntimeID)
	}
	return s
}

// observe keeps the session state up to date with one packet from the server.
func (s *session) observe(pk packet.Packet) {
	check(s.p, pk)
	s.checkRaw(pk)
	s.counts[fmt.Sprintf("%T", pk)]++
	if *verbose {
		switch pk := pk.(type) {
		case *packet.Text:
			fmt.Printf("    text %d %q %q %v\n", pk.TextType, pk.SourceName, pk.Message, pk.Parameters)
		case *packet.ContainerOpen, *packet.ContainerClose, *packet.Respawn, *packet.ItemStackResponse, *packet.ChangeDimension, *packet.SetHealth, *packet.ToastRequest, *packet.StopSound, *packet.ModalFormRequest:
			fmt.Printf("    %T %+v\n", pk, pk)
		case *packet.InventoryContent:
			fmt.Printf("    InventoryContent window %d, %d items\n", pk.WindowID, len(pk.Content))
		case *packet.DeathInfo:
			fmt.Printf("    DeathInfo %q %v\n", pk.Cause, pk.Messages)
		case *packet.UpdateAttributes:
			for _, a := range pk.Attributes {
				if a.Name == "minecraft:health" && pk.EntityRuntimeID == s.data.EntityRuntimeID {
					fmt.Printf("    health %v\n", a.Value)
				}
			}
		case *packet.AddActor:
			fmt.Printf("    AddActor %s %d\n", pk.EntityType, pk.EntityRuntimeID)
		case *packet.BlockActorData:
			fmt.Printf("    BlockActorData %v %v\n", pk.Position, pk.NBTData)
		case *packet.UpdateBlock:
			fmt.Printf("    UpdateBlock %v %d layer %d\n", pk.Position, pk.NewBlockRuntimeID, pk.Layer)
		case *packet.ActorEvent:
			fmt.Printf("    ActorEvent %d %d\n", pk.EntityRuntimeID, pk.EventType)
		}
	}
	switch pk := pk.(type) {
	case *packet.MovePlayer:
		if pk.EntityRuntimeID == s.data.EntityRuntimeID {
			s.pos = pk.Position
			s.moved++
		}
	case *packet.ItemRegistry:
		for _, it := range pk.Items {
			s.items[it.Name] = int32(it.RuntimeID)
		}
	case *packet.InventoryContent:
		if pk.WindowID == protocol.WindowIDInventory {
			for i, it := range pk.Content {
				if i < 36 {
					s.hotbar[byte(i)] = it
				}
			}
		}
	case *packet.InventorySlot:
		if pk.WindowID == protocol.WindowIDInventory && pk.Slot < 36 {
			s.hotbar[byte(pk.Slot)] = pk.NewItem
		}
	case *packet.CraftingData:
		if pk.ClearRecipes {
			s.recipes = nil
		}
		s.recipes = append(s.recipes, pk.ShapelessRecipes...)
	case *packet.Respawn:
		if pk.State == packet.RespawnStateSearchingForSpawn {
			s.dead = true
		}
	case *packet.SetPlayerGameType:
		s.gameMode = pk.GameType
	case *packet.ChangeDimension:
		s.pos = pk.Position
		_ = s.conn.WritePacket(&packet.PlayerAction{
			EntityRuntimeID: s.data.EntityRuntimeID,
			ActionType:      protocol.PlayerActionDimensionChangeDone,
		})
	}
}

// changedTo waits for the change into dim and the server's ack of it, which the client waits
// for before it leaves the loading screen (since 1.19.50).
func (s *session) changedTo(what string, dim int32) bool {
	if !s.wait(what, 10*time.Second, is(func(c *packet.ChangeDimension) bool { return c.Dimension == dim })) {
		return false
	}
	return s.wait(what+": dimension change ack", 2*time.Second, is(func(a *packet.PlayerAction) bool {
		return a.ActionType == protocol.PlayerActionDimensionChangeDone
	}))
}

// settled plays for d after an arrival and fails when the server keeps correcting the position.
func (s *session) settled(what string, d time.Duration) bool {
	before := s.moved
	s.idle(d)
	if n := s.moved - before; n > 1 {
		s.p.add("%s: %d position corrections while standing still", what, n)
		return false
	}
	return true
}

// input sends one player_auth_input tick (walking back and forth while walking is on).
func (s *session) input(blocks []protocol.PlayerBlockAction) {
	s.tick++
	flags := protocol.NewInputFlags(packet.InputFlagCount)
	delta := mgl32.Vec3{}
	if s.walking {
		s.walked++
		if s.walked%60 == 0 {
			s.step = s.step.Mul(-1)
		}
		s.pos = s.pos.Add(s.step)
		delta = s.step
		flags.Set(packet.InputFlagUp)
	}
	if len(blocks) > 0 {
		flags.Set(packet.InputFlagPerformBlockActions)
	}
	for _, f := range s.once {
		flags.Set(f)
	}
	s.once = nil
	_ = s.conn.WritePacket(&packet.PlayerAuthInput{
		Pitch:            60,
		Position:         s.pos,
		MoveVector:       mgl32.Vec2{0, 1},
		InputData:        flags,
		InputMode:        packet.InputModeMouse,
		PlayMode:         packet.PlayModeNormal,
		InteractionModel: packet.InteractionModelCrosshair,
		Tick:             s.tick,
		Delta:            delta,
		BlockActions:     protocol.Option(blocks),
	})
}

// wait handles packets (and sends input every tick) until f accepts one or the time is up.
func (s *session) wait(what string, timeout time.Duration, f func(packet.Packet) bool) bool {
	deadline := time.After(timeout)
	for {
		select {
		case pk, ok := <-s.in:
			if !ok {
				if !s.closed {
					s.p.add("connection closed while waiting for %s", what)
					s.closed = true
				}
				return false
			}
			s.observe(pk)
			if f != nil && f(pk) {
				return true
			}
		case <-s.ticker.C:
			s.input(nil)
		case <-deadline:
			if f != nil {
				s.p.add("step %q: no answer within %v", what, timeout)
			}
			return f == nil
		}
	}
}

// idle plays for a while without expecting anything.
func (s *session) idle(d time.Duration) { s.wait("idle", d, nil) }

func (s *session) command(line string) {
	_ = s.conn.WritePacket(&packet.CommandRequest{
		CommandLine:   "/" + line,
		CommandOrigin: protocol.CommandOrigin{Origin: protocol.CommandOriginPlayer},
		Version:       "52",
	})
}

// commandThen runs a command and waits for the answer f expects.
func (s *session) commandThen(line string, f func(packet.Packet) bool) bool {
	s.command(line)
	return s.wait("/"+line, 10*time.Second, f)
}

func (s *session) feet() protocol.BlockPos {
	return protocol.BlockPos{int32(floor(s.pos[0])), int32(floor(s.pos[1] - 1.62)), int32(floor(s.pos[2]))}
}

func floor(v float32) float32 {
	i := float32(int32(v))
	if i > v {
		i--
	}
	return i
}

func (s *session) slotOf(name string) (byte, protocol.ItemInstance, bool) {
	id, ok := s.items[name]
	if !ok {
		return 0, protocol.ItemInstance{}, false
	}
	for slot := byte(0); slot < 9; slot++ {
		if it := s.hotbar[slot]; it.Stack.NetworkID == id && it.Stack.Count > 0 {
			return slot, it, true
		}
	}
	return 0, protocol.ItemInstance{}, false
}

func (s *session) freeSlot() byte {
	for slot := byte(0); slot < 9; slot++ {
		if s.hotbar[slot].Stack.Count == 0 {
			return slot
		}
	}
	return 8
}

// hasAnywhere is whether the inventory holds the item.
func (s *session) hasAnywhere(name string) func(packet.Packet) bool {
	return func(packet.Packet) bool {
		id, ok := s.items[name]
		for _, it := range s.hotbar {
			if ok && it.Stack.NetworkID == id && it.Stack.Count > 0 {
				return true
			}
		}
		return false
	}
}

// held is whether the inventory holds the item with a stack f accepts.
func (s *session) held(name string, f func(protocol.ItemStack) bool) func(packet.Packet) bool {
	return func(packet.Packet) bool {
		id, ok := s.items[name]
		for _, it := range s.hotbar {
			if ok && it.Stack.NetworkID == id && it.Stack.Count > 0 && f(it.Stack) {
				return true
			}
		}
		return false
	}
}

func (s *session) hasItem(name string) func(packet.Packet) bool {
	return func(packet.Packet) bool { _, _, ok := s.slotOf(name); return ok }
}

func (s *session) useOn(pos protocol.BlockPos, face int32, slot byte) {
	_ = s.conn.WritePacket(&packet.InventoryTransaction{TransactionData: &protocol.UseItemTransactionData{
		ActionType:      protocol.UseItemActionClickBlock,
		TriggerType:     protocol.TriggerTypePlayerInput,
		BlockPosition:   pos,
		BlockFace:       face,
		HotBarSlot:      int32(slot),
		HeldItem:        s.hotbar[slot],
		Position:        s.pos,
		ClickedPosition: mgl32.Vec3{0.5, 1, 0.5},
	}})
}

func blockAt(pos protocol.BlockPos) func(packet.Packet) bool {
	return func(pk packet.Packet) bool {
		u, ok := pk.(*packet.UpdateBlock)
		return ok && u.Position == pos && u.Layer == 0
	}
}

func is[T packet.Packet](f func(T) bool) func(packet.Packet) bool {
	return func(pk packet.Packet) bool {
		t, ok := pk.(T)
		return ok && (f == nil || f(t))
	}
}

func (s *session) stackRequest(actions ...protocol.StackRequestAction) bool {
	id := s.request
	s.request -= 2
	_ = s.conn.WritePacket(&packet.ItemStackRequest{Requests: []protocol.ItemStackRequest{{RequestID: id, Actions: actions}}})
	return s.wait(fmt.Sprintf("item stack response %d", id), 5*time.Second, is(func(r *packet.ItemStackResponse) bool {
		for _, resp := range r.Responses {
			if resp.RequestID == id {
				if resp.Status != protocol.ItemStackResponseStatusOK {
					s.p.add("item stack request %d refused (status %d)", id, resp.Status)
				}
				return true
			}
		}
		return false
	}))
}

func slotInfo(container, slot byte, stack int32) protocol.StackRequestSlotInfo {
	return protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: container}, Slot: slot, StackNetworkID: stack}
}

// respawn presses the death screen's button.
func (s *session) respawn() bool {
	_ = s.conn.WritePacket(&packet.Respawn{State: packet.RespawnStateClientReadyToSpawn, EntityRuntimeID: s.data.EntityRuntimeID})
	_ = s.conn.WritePacket(&packet.PlayerAction{EntityRuntimeID: s.data.EntityRuntimeID, ActionType: protocol.PlayerActionRespawn})
	ok := s.wait("respawn", 10*time.Second, is(func(r *packet.Respawn) bool { return r.State == packet.RespawnStateReadyToSpawn }))
	s.dead = false
	return ok
}

// run plays the whole session.
func (s *session) run(idle time.Duration) {
	steps := []struct {
		name string
		run  func() bool
	}{
		{"walk", func() bool { s.walking = true; s.idle(3 * time.Second); s.walking = false; return true }},
		{"inventory", func() bool {
			_ = s.conn.WritePacket(&packet.Interact{ActionType: packet.InteractActionOpenInventory, TargetEntityRuntimeID: s.data.EntityRuntimeID})
			var window byte
			if !s.wait("inventory open", 5*time.Second, is(func(o *packet.ContainerOpen) bool { window = o.WindowID; return true })) {
				return false
			}
			_ = s.conn.WritePacket(&packet.ContainerClose{WindowID: window})
			return s.wait("inventory close", 5*time.Second, is[*packet.ContainerClose](nil))
		}},
		{"chat", func() bool {
			_ = s.conn.WritePacket(&packet.Text{TextType: packet.TextTypeChat, SourceName: s.name, Message: "strict client check"})
			return s.wait("chat echo", 5*time.Second, is(func(t *packet.Text) bool { return strings.Contains(t.Message, "strict client check") }))
		}},
		{"plugin form", func() bool {
			if s.formCommand == "" {
				return true
			}
			var req *packet.ModalFormRequest
			if !s.commandThen(s.formCommand, is(func(f *packet.ModalFormRequest) bool { req = f; return true })) {
				return false
			}
			var form struct {
				Type    string          `json:"type"`
				Content json.RawMessage `json:"content"`
			}
			if err := json.Unmarshal(req.FormData, &form); err != nil {
				s.p.add("plugin form: invalid JSON %q: %v", req.FormData, err)
				return false
			}
			answer := "0"
			switch form.Type {
			case "modal":
				answer = "true"
			case "custom_form":
				var elements []map[string]any
				_ = json.Unmarshal(form.Content, &elements)
				values := make([]any, len(elements))
				for i, e := range elements {
					values[i] = e["default"]
				}
				b, _ := json.Marshal(values)
				answer = string(b)
			}
			_ = s.conn.WritePacket(&packet.ModalFormResponse{FormID: req.FormID, ResponseData: protocol.Option([]byte(answer))})
			return s.wait("plugin form answer", 5*time.Second, is(func(t *packet.Text) bool { return strings.Contains(t.Message, s.formExpect) }))
		}},
		{"creative", func() bool {
			return s.commandThen("gamemode creative", is(func(g *packet.SetPlayerGameType) bool { return g.GameType == 1 }))
		}},
		{"break", func() bool {
			f := s.feet()
			target := protocol.BlockPos{f[0] + 2, f[1] - 1, f[2]}
			s.command(fmt.Sprintf("setblock %d %d %d stone", target[0], target[1]-1, target[2]))
			// Setting the block it already is gives no update.
			s.command(fmt.Sprintf("setblock %d %d %d air", target[0], target[1], target[2]))
			if !s.commandThen(fmt.Sprintf("setblock %d %d %d dirt", target[0], target[1], target[2]), blockAt(target)) {
				return false
			}
			s.input([]protocol.PlayerBlockAction{{Action: protocol.PlayerActionStartBreak, BlockPos: target, Face: 1}})
			return s.wait("block broken", 5*time.Second, blockAt(target))
		}},
		{"place", func() bool {
			if !s.commandThen("give @s cobblestone 16", s.hasItem("minecraft:cobblestone")) {
				return false
			}
			slot, _, _ := s.slotOf("minecraft:cobblestone")
			f := s.feet()
			below := protocol.BlockPos{f[0] + 2, f[1] - 2, f[2]}
			s.useOn(below, 1, slot)
			return s.wait("block placed", 5*time.Second, blockAt(protocol.BlockPos{f[0] + 2, f[1] - 1, f[2]}))
		}},
		{"chest", func() bool {
			f := s.feet()
			chest := protocol.BlockPos{f[0], f[1], f[2] + 2}
			if !s.commandThen(fmt.Sprintf(`setblock %d %d %d chest{Items:[{Slot:0b,id:"minecraft:diamond",count:3}]}`, chest[0], chest[1], chest[2]), blockAt(chest)) {
				return false
			}
			s.useOn(chest, 1, 0)
			var window byte
			if !s.wait("chest open", 5*time.Second, is(func(o *packet.ContainerOpen) bool { window = o.WindowID; return true })) {
				return false
			}
			var first protocol.ItemInstance
			if !s.wait("chest content", 5*time.Second, is(func(c *packet.InventoryContent) bool {
				if c.WindowID == uint32(window) && len(c.Content) > 0 && c.Content[0].Stack.Count > 0 {
					first = c.Content[0]
					return true
				}
				return false
			})) {
				return false
			}
			take := &protocol.TakeStackRequestAction{}
			take.Count = byte(first.Stack.Count)
			take.Source = slotInfo(containerLevelEntity, 0, first.StackNetworkID)
			take.Destination = slotInfo(containerHotbar, s.freeSlot(), 0)
			s.stackRequest(take)
			_ = s.conn.WritePacket(&packet.ContainerClose{WindowID: window})
			return s.wait("chest close", 5*time.Second, is[*packet.ContainerClose](nil))
		}},
		{"survival", func() bool {
			return s.commandThen("gamemode survival", is(func(g *packet.SetPlayerGameType) bool { return g.GameType == 0 }))
		}},
		{"crafting", func() bool {
			if !s.commandThen("give @s oak_log 2", s.hasItem("minecraft:oak_log")) {
				return false
			}
			// Bedrock crafts with the inventory open.
			_ = s.conn.WritePacket(&packet.Interact{ActionType: packet.InteractActionOpenInventory, TargetEntityRuntimeID: s.data.EntityRuntimeID})
			var window byte
			if !s.wait("inventory open", 5*time.Second, is(func(o *packet.ContainerOpen) bool { window = o.WindowID; return true })) {
				return false
			}
			defer func() {
				_ = s.conn.WritePacket(&packet.ContainerClose{WindowID: window})
				s.wait("inventory close", 5*time.Second, is[*packet.ContainerClose](nil))
			}()
			slot, log, _ := s.slotOf("minecraft:oak_log")
			planks := s.items["minecraft:oak_planks"]
			var recipe *protocol.ShapelessRecipe
			find := func(packet.Packet) bool {
				for i := range s.recipes {
					if sr := &s.recipes[i]; len(sr.Output) == 1 && sr.Output[0].NetworkID == planks && len(sr.Input) == 1 {
						if d, ok := sr.Input[0].Descriptor.(*protocol.DefaultItemDescriptor); ok && d.Name == "minecraft:oak_log" {
							recipe = sr
						}
					}
				}
				return recipe != nil
			}
			// The recipe unlock may come after the item.
			if !find(nil) {
				s.wait("oak planks recipe", 5*time.Second, find)
			}
			if recipe == nil {
				s.p.add("no oak planks recipe after getting oak logs (%d recipes)", len(s.recipes))
				return false
			}
			take := &protocol.TakeStackRequestAction{}
			take.Count = byte(recipe.Output[0].Count)
			take.Source = slotInfo(containerCreatedOutput, 50, s.request)
			take.Destination = slotInfo(containerHotbar, s.freeSlot(), 0)
			if !s.stackRequest(
				&protocol.AutoCraftRecipeStackRequestAction{RecipeNetworkID: recipe.RecipeNetworkID, NumberOfCrafts: 1, Ingredients: recipe.Input},
				&protocol.ConsumeStackRequestAction{DestroyStackRequestAction: protocol.DestroyStackRequestAction{Count: 1, Source: slotInfo(containerHotbar, slot, log.StackNetworkID)}},
				take,
			) {
				return false
			}
			return s.wait("planks", 5*time.Second, s.hasItem("minecraft:oak_planks"))
		}},
		{"combat", func() bool {
			f := s.feet()
			var zombie uint64
			if !s.commandThen(fmt.Sprintf("summon zombie %d %d %d {NoAI:1b}", f[0]+2, f[1], f[2]), is(func(a *packet.AddActor) bool {
				zombie = a.EntityRuntimeID
				return a.EntityType == "minecraft:zombie"
			})) {
				return false
			}
			_ = s.conn.WritePacket(&packet.InventoryTransaction{TransactionData: &protocol.UseItemOnEntityTransactionData{
				TargetEntityRuntimeID: zombie, ActionType: protocol.UseItemOnEntityActionAttack, Position: s.pos,
			}})
			_ = s.conn.WritePacket(&packet.Animate{ActionType: packet.AnimateActionSwingArm, EntityRuntimeID: s.data.EntityRuntimeID})
			if !s.wait("zombie hurt", 5*time.Second, is(func(e *packet.ActorEvent) bool {
				return e.EntityRuntimeID == zombie && e.EventType == packet.ActorEventHurt
			})) {
				return false
			}
			// An entity teleport (teleport_entity) must move the zombie on Bedrock too.
			target := mgl32.Vec3{float32(f[0]) + 4.5, float32(f[1]), float32(f[2]) + 0.5}
			if !s.commandThen(fmt.Sprintf("tp @e[type=zombie,limit=1,sort=nearest] %v %v %v", target[0], target[1], target[2]), is(func(m *packet.MoveActorAbsolute) bool {
				return m.EntityRuntimeID == zombie && m.Position.Sub(target).Len() < 2.5
			})) {
				return false
			}
			s.command("kill @e[type=zombie]")
			return s.commandThen("damage @s 1", is(func(e *packet.ActorEvent) bool {
				return e.EntityRuntimeID == s.data.EntityRuntimeID && e.EventType == packet.ActorEventHurt
			}))
		}},
		{"commands", func() bool {
			for _, c := range []string{
				"time set day", "weather rain", "weather clear", "title @s title Strict", "title @s actionbar check",
				"effect give @s speed 5", "effect clear @s", "playsound minecraft:entity.pig.ambient master @s",
				"xp add @s 5 levels", "difficulty hard",
				"give @s minecraft:firework_rocket[fireworks={flight_duration:2,explosions:[{shape:star,colors:[I;16711680],has_trail:true}]}]",
				"give @s minecraft:white_banner[banner_patterns=[{pattern:stripe_top,color:red}]]",
				"give @s minecraft:shield[banner_patterns=[{pattern:cross,color:blue}],base_color=yellow]",
				"give @s minecraft:diamond_chestplate[trim={material:gold,pattern:coast}]",
				"give @s minecraft:suspicious_stew[suspicious_stew_effects=[{id:night_vision,duration:100}]]",
				"give @s minecraft:firework_star[firework_explosion={shape:small_ball,colors:[I;255]}]",
			} {
				s.command(c)
				s.idle(150 * time.Millisecond)
			}
			s.idle(time.Second)
			return true
		}},
		{"toast", func() bool {
			s.command("advancement revoke @s only minecraft:story/mine_stone")
			return s.commandThen("advancement grant @s only minecraft:story/mine_stone", is[*packet.ToastRequest](nil))
		}},
		{"stop sound", func() bool { return s.commandThen("stopsound @s", is[*packet.StopSound](nil)) }},
		{"dialog", func() bool {
			var form uint32
			if !s.commandThen("dialog show @s minecraft:server_links", is(func(f *packet.ModalFormRequest) bool { form = f.FormID; return true })) {
				return false
			}
			_ = s.conn.WritePacket(&packet.ModalFormResponse{FormID: form, CancelReason: protocol.Option[uint8](packet.ModalFormCancelReasonUserClosed)})
			s.command(`dialog show @s {type:"minecraft:multi_action",title:"Strict",inputs:[{type:"minecraft:text",key:"name",label:"Name"},{type:"minecraft:boolean",key:"ok",label:"OK"}],actions:[{label:"Say",action:{type:"minecraft:dynamic/run_command",template:"say $(name) $(ok)"}},{label:"Custom",action:{type:"minecraft:dynamic/custom",id:"strict:check"}}]}`)
			if !s.wait("dialog form", 5*time.Second, is(func(f *packet.ModalFormRequest) bool { form = f.FormID; return true })) {
				return false
			}
			_ = s.conn.WritePacket(&packet.ModalFormResponse{FormID: form, ResponseData: protocol.Option([]byte(`[0,"Bot",true]`))})
			return s.wait("dialog command", 5*time.Second, is(func(t *packet.Text) bool { return strings.Contains(t.Message, "Bot true") }))
		}},
		{"world border", func() bool {
			p := s.pos
			s.command(fmt.Sprintf("worldborder center %d %d", int(p[0])+3, int(p[2])))
			ok := s.commandThen("worldborder set 8", is(func(e *packet.LevelEvent) bool { return e.EventType == packet.LevelEventParticleDenyBlock }))
			// Walking through the border: the client is stopped at it (half a player inside;
			// the command centres the border on the block).
			edge := float32(int(p[0])+3) + 0.5 + 4 - 0.3
			s.pos[0] = edge + 2
			s.input(nil)
			ok = ok && s.wait("border stop", 5*time.Second, is(func(m *packet.MovePlayer) bool {
				return m.EntityRuntimeID == s.data.EntityRuntimeID && m.Position[0] <= edge+0.01
			}))
			s.command("worldborder set 1000")
			return ok
		}},
		{"piston", func() bool {
			f := s.feet()
			base := protocol.BlockPos{f[0] + 3, f[1], f[2] + 3}
			front := protocol.BlockPos{base[0] + 1, base[1], base[2]}
			s.command(fmt.Sprintf("fill %d %d %d %d %d %d air", base[0], base[1], base[2], base[0]+3, base[1]+1, base[2]))
			s.command(fmt.Sprintf("setblock %d %d %d sticky_piston[facing=east]", base[0], base[1], base[2]))
			if !s.commandThen(fmt.Sprintf("setblock %d %d %d oak_planks", front[0], front[1], front[2]), blockAt(front)) {
				return false
			}
			s.idle(200 * time.Millisecond)
			actor := func(id string, f func(map[string]any) bool) func(packet.Packet) bool {
				return is(func(a *packet.BlockActorData) bool { return a.NBTData["id"] == id && f(a.NBTData) })
			}
			arm := func(state uint8) func(packet.Packet) bool {
				return actor("PistonArm", func(n map[string]any) bool { return n["State"] == state })
			}
			moving := func(expanding uint8) func(packet.Packet) bool {
				return actor("MovingBlock", func(n map[string]any) bool {
					b, _ := n["movingBlock"].(map[string]any)
					return n["expanding"] == expanding && b["name"] == "minecraft:oak_planks"
				})
			}
			// Powered from above: the planks move (sent before the arm) and the arm extends.
			s.command(fmt.Sprintf("setblock %d %d %d redstone_block", base[0], base[1]+1, base[2]))
			if !s.wait("planks pushed", 5*time.Second, moving(1)) || !s.wait("piston extending", 5*time.Second, arm(1)) ||
				!s.wait("piston extended", 5*time.Second, arm(2)) {
				return false
			}
			s.idle(300 * time.Millisecond)
			// Unpowered: the sticky piston pulls them back.
			s.command(fmt.Sprintf("setblock %d %d %d air", base[0], base[1]+1, base[2]))
			return s.wait("planks pulled", 5*time.Second, moving(0)) && s.wait("piston retracting", 5*time.Second, arm(3)) &&
				s.wait("piston retracted", 5*time.Second, arm(0))
		}},
		{"player head", func() bool {
			f := s.feet()
			// A head with a Mojang skin becomes a small player entity with the head model.
			cmd := fmt.Sprintf(`setblock %d %d %d player_head[rotation=4]{profile:{properties:[{name:"textures",value:"%s"}]}}`, f[0]-2, f[1], f[2], headTextures)
			return s.commandThen(cmd, is(func(a *packet.AddPlayer) bool { return a.Username == "" }))
		}},
		{"lectern", func() bool {
			f := s.feet()
			pos := protocol.BlockPos{f[0], f[1], f[2] - 2}
			s.command("gamemode survival")
			if !s.commandThen(fmt.Sprintf(`setblock %d %d %d lectern[has_book=true]{Book:{id:"minecraft:writable_book",count:1}}`, pos[0], pos[1], pos[2]), blockAt(pos)) {
				return false
			}
			s.idle(300 * time.Millisecond)
			// Hitting the lectern takes the book (Bedrock behaviour).
			s.input([]protocol.PlayerBlockAction{{Action: protocol.PlayerActionStartBreak, BlockPos: pos, Face: 1}})
			return s.wait("book taken", 5*time.Second, s.hasAnywhere("minecraft:writable_book"))
		}},
		{"sleep", func() bool {
			s.command("gamemode creative")
			f := s.feet()
			foot := protocol.BlockPos{f[0] - 1, f[1], f[2] + 1}
			s.command("time set night")
			s.command(fmt.Sprintf("fill %d %d %d %d %d %d air", foot[0], foot[1], foot[2]-1, foot[0], foot[1]+1, foot[2]))
			s.command(fmt.Sprintf("setblock %d %d %d red_bed[facing=north,part=head]", foot[0], foot[1], foot[2]-1))
			if !s.commandThen(fmt.Sprintf("setblock %d %d %d red_bed[facing=north,part=foot]", foot[0], foot[1], foot[2]), blockAt(foot)) {
				return false
			}
			own := s.data.EntityRuntimeID
			sleeping := func(want byte) func(packet.Packet) bool {
				return is(func(d *packet.SetActorData) bool {
					v, ok := d.EntityMetadata[protocol.EntityDataKeyPlayerFlags].(byte)
					return d.EntityRuntimeID == own && ok && v == want
				})
			}
			s.useOn(foot, 1, 0)
			if !s.wait("asleep", 5*time.Second, sleeping(2)) {
				return false
			}
			// The "Leave bed" button.
			_ = s.conn.WritePacket(&packet.PlayerAction{EntityRuntimeID: own, ActionType: protocol.PlayerActionStopSleeping})
			ok := s.wait("woken up", 5*time.Second, is(func(a *packet.Animate) bool {
				return a.EntityRuntimeID == own && a.ActionType == packet.AnimateActionStopSleep
			}))
			s.command("time set day")
			return ok
		}},
		{"totem", func() bool {
			s.command("gamemode survival")
			s.command("item replace entity @s weapon.offhand with minecraft:totem_of_undying")
			s.idle(300 * time.Millisecond)
			own := s.data.EntityRuntimeID
			if !s.commandThen("damage @s 1000", is(func(e *packet.ActorEvent) bool {
				return e.EntityRuntimeID == own && e.EventType == packet.ActorEventTalismanActivate
			})) {
				return false
			}
			// The totem gives absorption.
			return s.wait("absorption", 5*time.Second, is(func(u *packet.UpdateAttributes) bool {
				for _, a := range u.Attributes {
					if a.Name == "minecraft:absorption" && a.Value > 0 {
						return true
					}
				}
				return false
			}))
		}},
		{"breed", func() bool {
			// The hotbar is full after the commands step.
			s.command("clear @s")
			s.idle(300 * time.Millisecond)
			if !s.commandThen("give @s wheat 4", s.hasItem("minecraft:wheat")) {
				return false
			}
			slot, _, _ := s.slotOf("minecraft:wheat")
			f := s.feet()
			var cow uint64
			if !s.commandThen(fmt.Sprintf("summon cow %d %d %d {NoAI:1b}", f[0]+2, f[1], f[2]), is(func(a *packet.AddActor) bool {
				cow = a.EntityRuntimeID
				return a.EntityType == "minecraft:cow"
			})) {
				return false
			}
			_ = s.conn.WritePacket(&packet.InventoryTransaction{TransactionData: &protocol.UseItemOnEntityTransactionData{
				TargetEntityRuntimeID: cow, ActionType: protocol.UseItemOnEntityActionInteract, HotBarSlot: int32(slot), Position: s.pos,
			}})
			ok := s.wait("love hearts", 5*time.Second, is(func(e *packet.ActorEvent) bool {
				return e.EntityRuntimeID == cow && e.EventType == packet.ActorEventLoveHearts
			}))
			s.command("kill @e[type=cow]")
			return ok
		}},
		{"cooldown", func() bool {
			// A swing restarts the attack strength: the cooldown bar shows under the crosshair.
			_ = s.conn.WritePacket(&packet.Animate{ActionType: packet.AnimateActionSwingArm, EntityRuntimeID: s.data.EntityRuntimeID})
			return s.wait("cooldown bar", 5*time.Second, is(func(t *packet.SetTitle) bool {
				return t.ActionType == packet.TitleActionSetSubtitle && strings.Contains(t.Text, "˙")
			}))
		}},
		{"off hand", func() bool {
			// An empty main hand passes a use on stone to the torch in the off hand.
			s.command("clear @s")
			s.command("item replace entity @s weapon.offhand with minecraft:torch")
			s.idle(300 * time.Millisecond)
			f := s.feet()
			stone := protocol.BlockPos{f[0] - 2, f[1], f[2] - 2}
			s.command(fmt.Sprintf("setblock %d %d %d air", stone[0], stone[1]+1, stone[2]))
			if !s.commandThen(fmt.Sprintf("setblock %d %d %d stone", stone[0], stone[1], stone[2]), blockAt(stone)) {
				return false
			}
			s.useOn(stone, 1, s.freeSlot())
			return s.wait("torch placed from the off hand", 5*time.Second, func(pk packet.Packet) bool {
				empty := func(items []protocol.ItemInstance) bool { return len(items) > 0 && items[0].Stack.Count == 0 }
				switch pk := pk.(type) {
				case *packet.InventoryContent:
					return pk.WindowID == protocol.WindowIDOffHand && empty(pk.Content)
				case *packet.InventorySlot:
					return pk.WindowID == protocol.WindowIDOffHand && pk.NewItem.Stack.Count == 0
				}
				return false
			})
		}},
		{"game rules", func() bool {
			// Java shows coordinates (F3) unless reduced_debug_info is on.
			shown := false
			for _, r := range s.data.GameRules {
				if r.Name == "showcoordinates" {
					shown, _ = r.Value.(bool)
				}
			}
			if !shown {
				s.p.add("start_game: showcoordinates is not on")
			}
			changed := func(name string, want bool) func(packet.Packet) bool {
				return is(func(g *packet.GameRulesChanged) bool {
					for _, r := range g.GameRules {
						if v, ok := r.Value.(bool); ok && r.Name == name && v == want {
							return true
						}
					}
					return false
				})
			}
			ok := s.commandThen("gamerule reduced_debug_info true", changed("showcoordinates", false)) &&
				s.commandThen("gamerule reduced_debug_info false", changed("showcoordinates", true)) &&
				s.commandThen("gamerule immediate_respawn true", changed("doimmediaterespawn", true))
			s.command("gamerule immediate_respawn false")
			return shown && ok
		}},
		{"item tags", func() bool {
			s.command("clear @s")
			s.idle(300 * time.Millisecond)
			held := s.held
			// A loaded crossbow shows loaded.
			if !s.commandThen(`give @s crossbow[charged_projectiles=[{id:"minecraft:arrow",count:1}]]`, held("minecraft:crossbow", func(st protocol.ItemStack) bool {
				c, ok := st.NBTData["chargedItem"].(map[string]any)
				return ok && c["Name"] == "minecraft:arrow"
			})) {
				return false
			}
			// Unbreakable, and what it may break in adventure mode.
			if !s.commandThen(`give @s diamond_pickaxe[unbreakable={},can_break={blocks:"minecraft:stone"}]`, held("minecraft:diamond_pickaxe", func(st protocol.ItemStack) bool {
				return st.NBTData["Unbreakable"] == uint8(1) && slices.Contains(st.CanBreak, "minecraft:stone")
			})) {
				return false
			}
			// A lodestone compass and the position its tracking handle stands for.
			var handle int32
			if !s.commandThen(`give @s compass[lodestone_tracker={target:{dimension:"minecraft:overworld",pos:[I;1,64,1]},tracked:false}]`, held("minecraft:lodestone_compass", func(st protocol.ItemStack) bool {
				handle, _ = st.NBTData["trackingHandle"].(int32)
				return handle != 0
			})) {
				return false
			}
			_ = s.conn.WritePacket(&packet.PositionTrackingDBClientRequest{RequestAction: packet.PositionTrackingDBRequestActionQuery, TrackingID: handle})
			return s.wait("lodestone position", 5*time.Second, is(func(b *packet.PositionTrackingDBServerBroadcast) bool {
				return b.TrackingID == handle && b.BroadcastAction == packet.PositionTrackingDBBroadcastActionUpdate && fmt.Sprint(b.Payload["pos"]) == "[1 64 1]"
			}))
		}},
		{"item looks", func() bool {
			s.command("clear @s")
			s.idle(300 * time.Millisecond)
			// The glint override without enchantments: an empty ench list.
			if !s.commandThen(`give @s stick[enchantment_glint_override=true]`, s.held("minecraft:stick", func(st protocol.ItemStack) bool {
				_, ok := st.NBTData["ench"]
				return ok
			})) {
				return false
			}
			// A block tag in an adventure mode list.
			if !s.commandThen(`give @s iron_pickaxe[can_break={blocks:"#minecraft:logs"}]`, s.held("minecraft:iron_pickaxe", func(st protocol.ItemStack) bool {
				return slices.Contains(st.CanBreak, "minecraft:oak_log")
			})) {
				return false
			}
			// An item model of another Vanilla item shows that item.
			return s.commandThen(`give @s paper[item_model="minecraft:blaze_rod"]`, s.held("minecraft:blaze_rod", func(protocol.ItemStack) bool { return true }))
		}},
		{"bundle", func() bool {
			s.command("clear @s")
			s.command("gamemode survival")
			defer s.command("gamemode creative")
			// The contents are the dynamic container named by the item's bundle_id.
			var bundle uint32
			contents := func(f func([]protocol.ItemInstance) bool) func(packet.Packet) bool {
				return is(func(c *packet.InventoryContent) bool {
					id, ok := c.Container.DynamicContainerID.Value()
					if c.WindowID != 125 || !ok || c.Container.ContainerID != protocol.ContainerDynamic || !f(c.Content) {
						return false
					}
					bundle = id
					return true
				})
			}
			if !s.commandThen("give @s bundle", contents(func([]protocol.ItemInstance) bool { return true })) {
				return false
			}
			if !s.wait("bundle_id of the bundle", 5*time.Second, s.held("minecraft:bundle", func(st protocol.ItemStack) bool {
				return st.NBTData["bundle_id"] == int32(bundle)
			})) {
				return false
			}
			if !s.commandThen("give @s dirt 3", s.hasItem("minecraft:dirt")) {
				return false
			}
			dirt := s.items["minecraft:dirt"]
			slot, stack, _ := s.slotOf("minecraft:dirt")
			dynamic := func(slot byte, net int32) protocol.StackRequestSlotInfo {
				return protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerDynamic, DynamicContainerID: protocol.Option(bundle)}, Slot: slot, StackNetworkID: net}
			}
			place := &protocol.PlaceStackRequestAction{}
			place.Count = 3
			place.Source = slotInfo(containerHotbar, slot, stack.StackNetworkID)
			place.Destination = dynamic(0, 0)
			s.stackRequest(place)
			var inside protocol.ItemInstance
			if !s.wait("dirt in the bundle", 5*time.Second, contents(func(c []protocol.ItemInstance) bool {
				if len(c) > 0 && c[0].Stack.NetworkID == dirt && c[0].Stack.Count == 3 {
					inside = c[0]
					return true
				}
				return false
			})) {
				return false
			}
			take := &protocol.TakeStackRequestAction{}
			take.Count = 3
			take.Source = dynamic(0, inside.StackNetworkID)
			take.Destination = slotInfo(containerHotbar, s.freeSlot(), 0)
			s.stackRequest(take)
			return s.wait("bundle empty again", 5*time.Second, contents(func(c []protocol.ItemInstance) bool {
				return len(c) > 0 && c[0].Stack.Count == 0
			})) && s.wait("dirt back in the hotbar", 5*time.Second, s.hasItem("minecraft:dirt"))
		}},
		{"tick freeze", func() bool {
			// A frozen level stops the daylight cycle Bedrock runs itself.
			daylight := func(want bool) func(packet.Packet) bool {
				return is(func(g *packet.GameRulesChanged) bool {
					for _, r := range g.GameRules {
						if v, ok := r.Value.(bool); ok && r.Name == "dodaylightcycle" && v == want {
							return true
						}
					}
					return false
				})
			}
			return s.commandThen("tick freeze", daylight(false)) && s.commandThen("tick unfreeze", daylight(true))
		}},
		{"below name", func() bool {
			own := s.data.EntityRuntimeID
			line := func(f func(string) bool) func(packet.Packet) bool {
				return is(func(d *packet.SetActorData) bool {
					v, ok := d.EntityMetadata[protocol.EntityDataKeyScore].(string)
					return d.EntityRuntimeID == own && ok && f(v)
				})
			}
			s.command(`scoreboard objectives add strict dummy "Strict"`)
			s.command("scoreboard players set @s strict 7")
			s.idle(300 * time.Millisecond)
			if !s.commandThen("scoreboard objectives setdisplay below_name strict", line(func(v string) bool {
				return strings.HasPrefix(v, "7 ") && strings.HasSuffix(v, "Strict")
			})) {
				return false
			}
			if !s.commandThen("scoreboard players set @s strict 9", line(func(v string) bool { return strings.HasPrefix(v, "9 ") })) {
				return false
			}
			return s.commandThen("scoreboard objectives remove strict", line(func(v string) bool { return v == "" }))
		}},
		{"mount", func() bool {
			// The client predicts a ridden horse: it needs the horse's speed and jump strength.
			f := s.feet()
			var horse uint64
			if !s.commandThen(fmt.Sprintf(`summon horse %d %d %d {NoAI:1b,Tame:1b,attributes:[{id:"minecraft:jump_strength",base:0.9d}]}`, f[0]+2, f[1], f[2]), is(func(a *packet.AddActor) bool {
				horse = a.EntityRuntimeID
				return a.EntityType == "minecraft:horse"
			})) {
				return false
			}
			ok := s.wait("horse jump strength", 5*time.Second, is(func(u *packet.UpdateAttributes) bool {
				for _, a := range u.Attributes {
					if u.EntityRuntimeID == horse && a.Name == "minecraft:horse.jump_strength" && a.Value > 0.85 {
						return true
					}
				}
				return false
			}))
			s.command("kill @e[type=horse]")
			return ok
		}},
		{"elytra boost", func() bool {
			// A rocket used while gliding boosts the glide: Bedrock needs it as a movement effect.
			s.command("clear @s")
			s.command("gamemode survival")
			s.command("item replace entity @s armor.chest with minecraft:elytra")
			if !s.commandThen("give @s firework_rocket 3", s.hasItem("minecraft:firework_rocket")) {
				return false
			}
			s.command("tp @s ~ ~30 ~")
			s.idle(time.Second)
			s.once = append(s.once, packet.InputFlagStartGliding)
			s.idle(500 * time.Millisecond)
			slot, rocket, _ := s.slotOf("minecraft:firework_rocket")
			_ = s.conn.WritePacket(&packet.InventoryTransaction{TransactionData: &protocol.UseItemTransactionData{
				ActionType:  protocol.UseItemActionClickAir,
				TriggerType: protocol.TriggerTypePlayerInput,
				HotBarSlot:  int32(slot),
				HeldItem:    rocket,
				Position:    s.pos,
			}})
			ok := s.wait("glide boost", 5*time.Second, is(func(m *packet.MovementEffect) bool {
				return m.EntityRuntimeID == s.data.EntityRuntimeID && m.Type == packet.MovementEffectTypeGlideBoost && m.Duration > 0
			})) && s.wait("glide boost end", 5*time.Second, is(func(m *packet.MovementEffect) bool {
				return m.Type == packet.MovementEffectTypeGlideBoost && m.Duration == 0
			}))
			s.command("clear @s")
			s.command("gamemode creative")
			s.command("tp @s ~ ~-30 ~")
			s.idle(time.Second)
			return ok
		}},
		{"nether", func() bool {
			s.command("gamemode creative")
			s.command("execute in minecraft:the_nether run tp @s 0 130 0")
			return s.changedTo("tp to the nether", 1)
		}},
		{"overworld", func() bool {
			s.idle(2 * time.Second)
			p := s.data.PlayerPosition
			s.command(fmt.Sprintf("execute in minecraft:overworld run tp @s %d %d %d", int(p[0]), int(p[1]), int(p[2])))
			return s.changedTo("tp to the overworld", 0)
		}},
		{"portal", func() bool {
			// A nether portal next to the player, walked into, and the way back through the
			// portal the server builds or finds in the nether.
			s.idle(2 * time.Second)
			f := s.feet()
			x, y, z := f[0]+3, f[1], f[2]+3
			s.command(fmt.Sprintf("fill %d %d %d %d %d %d obsidian", x-1, y-1, z, x+2, y+3, z))
			s.command(fmt.Sprintf("fill %d %d %d %d %d %d nether_portal[axis=x]", x, y, z, x+1, y+2, z))
			s.idle(time.Second)
			s.command(fmt.Sprintf("tp @s %d %d %d.5", x+1, y, z))
			if !s.changedTo("portal to the nether", 1) || !s.settled("nether arrival", 2*time.Second) {
				return false
			}
			in := s.pos
			s.command("tp @s ~ ~5 ~")
			s.idle(1500 * time.Millisecond)
			s.command(fmt.Sprintf("tp @s %.3f %.3f %.3f", in[0], in[1]-1.62, in[2]))
			return s.changedTo("portal to the overworld", 0) && s.settled("overworld arrival", 3*time.Second)
		}},
		{"credits", func() bool {
			// The end exit portal: the credits, then the respawn in the overworld once the
			// client ends them.
			s.idle(2 * time.Second)
			s.command("gamemode creative")
			s.command("execute in minecraft:the_end run tp @s 0 100 0")
			if !s.changedTo("tp to the end", 2) || !s.settled("end arrival", 2*time.Second) {
				return false
			}
			f := s.feet()
			if !s.commandThen(fmt.Sprintf("setblock %d %d %d end_portal", f[0]+2, f[1], f[2]), blockAt(protocol.BlockPos{f[0] + 2, f[1], f[2]})) {
				return false
			}
			s.command(fmt.Sprintf("tp @s %d.5 %d %d.5", f[0]+2, f[1], f[2]))
			if !s.wait("credits", 10*time.Second, is(func(c *packet.ShowCredits) bool { return c.StatusType == packet.ShowCreditsStatusStart })) {
				return false
			}
			_ = s.conn.WritePacket(&packet.ShowCredits{PlayerRuntimeID: s.data.EntityRuntimeID, StatusType: packet.ShowCreditsStatusEnd})
			return s.changedTo("respawn after the credits", 0) && s.settled("overworld after the credits", 2*time.Second)
		}},
		{"death", func() bool {
			s.idle(2 * time.Second)
			s.command("gamemode survival")
			if !s.commandThen("kill @s", is(func(r *packet.Respawn) bool { return r.State == packet.RespawnStateSearchingForSpawn })) {
				return false
			}
			return s.respawn()
		}},
		{"walk again", func() bool { s.walking = true; s.idle(idle); s.walking = false; return true }},
	}
	for _, st := range steps {
		if s.closed {
			return
		}
		if s.dead {
			fmt.Println("dead before the step: respawning")
			if !s.respawn() {
				return
			}
		}
		start := time.Now()
		ok := st.run()
		fmt.Printf("step %-10s %-4v %v\n", st.name, map[bool]string{true: "ok", false: "FAIL"}[ok], time.Since(start).Round(time.Millisecond))
		if !ok {
			s.p.add("step %s failed", st.name)
		}
	}
}
