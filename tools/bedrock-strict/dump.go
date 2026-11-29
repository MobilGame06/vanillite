package main

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"sort"

	"github.com/sandertv/gophertunnel/minecraft"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

// checkDump decodes every packet of a session dump (SOULSHALE_BEDROCK_DUMP, see
// crates/soulshale-bedrock/src/dump.rs) like the strict client does and returns the number of
// problems found.
func checkDump(path string, p *problems) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer f.Close()
	r := bufio.NewReaderSize(f, 1<<20)
	magic := make([]byte, 6)
	if _, err := io.ReadFull(r, magic); err != nil || string(magic) != "VLBD1\n" {
		return fmt.Errorf("%s: not a Bedrock packet dump", path)
	}
	pool := packet.NewServerPool()
	s := &session{p: p, counts: map[string]int{}, items: map[string]int32{}}
	var shield int32
	started := false
	head := make([]byte, 13)
	for n := 0; ; n++ {
		if _, err := io.ReadFull(r, head); err != nil {
			if errors.Is(err, io.EOF) {
				break
			}
			return fmt.Errorf("record %d: %w", n, err)
		}
		kind, ms := head[0], binary.LittleEndian.Uint32(head[1:])
		id, size := binary.LittleEndian.Uint32(head[5:]), binary.LittleEndian.Uint32(head[9:])
		body := make([]byte, size)
		if _, err := io.ReadFull(r, body); err != nil {
			return fmt.Errorf("record %d: body: %w", n, err)
		}
		switch kind {
		case 2:
			fmt.Printf("%7dms info %s\n", ms, body)
			continue
		case 1:
			if *verbose {
				fmt.Printf("%7dms <- %d (%d bytes)\n", ms, id, size)
			}
			continue
		}
		newPk, ok := pool[id]
		if !ok {
			p.add("%dms: unknown packet %d (%d bytes)", ms, id, size)
			continue
		}
		pk := newPk()
		buf := bytes.NewBuffer(body)
		if err := decode(pk, buf, shield); err != nil {
			p.add("%dms: %T: %v", ms, pk, err)
			continue
		}
		if buf.Len() != 0 {
			p.add("%dms: %T: %d unread bytes: %x", ms, pk, buf.Len(), buf.Bytes()[:min(buf.Len(), 64)])
			continue
		}
		if *verbose {
			fmt.Printf("%7dms -> %T (%d bytes)\n", ms, pk, size)
		}
		if !started && !beforeStartGame[id] {
			// Vanilla and Geyser send nothing else first; the real client may not take it (#280).
			p.add("%dms: %T before StartGame", ms, pk)
		}
		switch pk := pk.(type) {
		case *packet.StartGame:
			started = true
			s.data = minecraft.GameData{UseBlockNetworkIDHashes: pk.UseBlockNetworkIDHashes, Dimension: pk.Dimension}
		case *packet.ItemRegistry:
			for _, it := range pk.Items {
				if it.Name == "minecraft:shield" {
					shield = int32(it.RuntimeID)
				}
			}
		}
		check(p, pk)
		s.checkRaw(pk)
		s.counts[fmt.Sprintf("%T", pk)]++
	}
	names := make([]string, 0, len(s.counts))
	for n := range s.counts {
		names = append(names, n)
	}
	sort.Strings(names)
	for _, n := range names {
		fmt.Printf("  %-40s %d\n", n, s.counts[n])
	}
	return nil
}

// beforeStartGame are the packets a server may send before StartGame.
var beforeStartGame = map[uint32]bool{
	packet.IDNetworkSettings: true, packet.IDPlayStatus: true, packet.IDServerToClientHandshake: true,
	packet.IDResourcePacksInfo: true, packet.IDResourcePackStack: true, packet.IDResourcePackDataInfo: true,
	packet.IDResourcePackChunkData: true, packet.IDDisconnect: true, packet.IDJigsawStructureData: true,
	packet.IDVoxelShapes: true, packet.IDStartGame: true,
}

// decode reads one packet body, turning the codec's panics into errors.
func decode(pk packet.Packet, buf *bytes.Buffer, shield int32) (err error) {
	defer func() {
		if r := recover(); r != nil {
			err = fmt.Errorf("%v", r)
		}
	}()
	pk.Marshal(protocol.NewReader(buf, shield, false))
	return nil
}
