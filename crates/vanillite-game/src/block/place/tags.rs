//! Vanilla's block tags that placement and shape updates read. The data packs' tags (with
//! `/reload`) are compiled into [`PlaceTags`] bit sets; the built-in lists, resolved from
//! Vanilla's data pack (`data/minecraft/tags/block`), serve only without data packs.
//!
//! The built-in lists are generated from the Vanilla tag files; regenerate rather than edit by
//! hand.

use std::collections::HashMap;

use vanillite_data::block::{BlockId, BlockState};

/// A block tag: its slot in [`PlaceTags`], its id and the built-in sorted block ids.
#[derive(Debug)]
pub struct Tag {
    index: usize,
    name: &'static str,
    built_in: &'static [u16],
}

impl Tag {
    const fn new(index: usize, name: &'static str, built_in: &'static [u16]) -> Tag {
        Tag {
            index,
            name,
            built_in,
        }
    }

    /// The tag id.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Whether `block` is in the tag.
    #[inline]
    pub fn contains(&self, block: BlockId) -> bool {
        crate::player::play::with_game_data(|d| {
            d.and_then(|d| d.place_tags.contains(self, block))
                .unwrap_or_else(|| self.built_in.binary_search(&block.0).is_ok())
        })
    }

    /// Whether the block of `state` is in the tag (`BlockState.is(TagKey)`).
    #[inline]
    pub fn has(&self, state: BlockState) -> bool {
        self.contains(state.block())
    }
}

/// The data packs' contents of every [`Tag`] as block id bit sets, by tag slot (empty without
/// data packs).
#[derive(Clone, Debug, Default)]
pub struct PlaceTags(Box<[Box<[u64]>]>);

impl PlaceTags {
    /// Whether `block` is in `tag` of the data packs; `None` without data packs.
    #[inline]
    pub fn contains(&self, tag: &Tag, block: BlockId) -> Option<bool> {
        let bits = self.0.get(tag.index)?;
        Some(
            bits.get(usize::from(block.0 >> 6))
                .is_some_and(|w| w >> (block.0 & 63) & 1 != 0),
        )
    }

    /// Compiles the block tags (tag id → block ids).
    pub fn from_tags(tags: &HashMap<String, Vec<u16>>) -> PlaceTags {
        if tags.is_empty() {
            return PlaceTags::default();
        }
        let words = vanillite_data::registry::BLOCK.len().div_ceil(64);
        PlaceTags(
            ALL.iter()
                .map(|t| {
                    let mut bits = vec![0u64; words];
                    for &b in tags.get(t.name).into_iter().flatten() {
                        if let Some(w) = bits.get_mut(usize::from(b >> 6)) {
                            *w |= 1 << (b & 63);
                        }
                    }
                    bits.into_boxed_slice()
                })
                .collect(),
        )
    }
}

/// `#minecraft:all_hanging_signs`.
pub static ALL_HANGING_SIGNS: Tag = Tag::new(
    0,
    "minecraft:all_hanging_signs",
    &[
        280, 281, 282, 283, 284, 285, 286, 287, 288, 289, 290, 291, 292, 293, 294, 295, 296, 297,
        298, 299, 300, 301, 302, 303, 304, 305,
    ],
);
/// `#minecraft:animals_spawnable_on`.
pub static ANIMALS_SPAWNABLE_ON: Tag = Tag::new(1, "minecraft:animals_spawnable_on", &[8]);
/// `#minecraft:anvil`.
pub static ANVIL: Tag = Tag::new(2, "minecraft:anvil", &[520, 521, 522]);
/// `#minecraft:banners`.
pub static BANNERS: Tag = Tag::new(
    3,
    "minecraft:banners",
    &[
        617, 618, 619, 620, 621, 622, 623, 624, 625, 626, 627, 628, 629, 630, 631, 632, 633, 634,
        635, 636, 637, 638, 639, 640, 641, 642, 643, 644, 645, 646, 647, 648,
    ],
);
/// `#minecraft:bars`.
pub static BARS: Tag = Tag::new(
    4,
    "minecraft:bars",
    &[391, 392, 393, 394, 395, 396, 397, 398, 399],
);
/// `#minecraft:beds`.
pub static BEDS: Tag = Tag::new(
    5,
    "minecraft:beds",
    &[
        119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134,
    ],
);
/// `#minecraft:campfires`.
pub static CAMPFIRES: Tag = Tag::new(6, "minecraft:campfires", &[949, 950]);
/// `#minecraft:candle_cakes`.
pub static CANDLE_CAKES: Tag = Tag::new(
    7,
    "minecraft:candle_cakes",
    &[
        1051, 1052, 1053, 1054, 1055, 1056, 1057, 1058, 1059, 1060, 1061, 1062, 1063, 1064, 1065,
        1066, 1067,
    ],
);
/// `#minecraft:candles`.
pub static CANDLES: Tag = Tag::new(
    8,
    "minecraft:candles",
    &[
        1034, 1035, 1036, 1037, 1038, 1039, 1040, 1041, 1042, 1043, 1044, 1045, 1046, 1047, 1048,
        1049, 1050,
    ],
);
/// `#minecraft:cannot_support_kelp`.
pub static CANNOT_SUPPORT_KELP: Tag = Tag::new(9, "minecraft:cannot_support_kelp", &[729]);
/// `#minecraft:cannot_support_seagrass`.
pub static CANNOT_SUPPORT_SEAGRASS: Tag = Tag::new(10, "minecraft:cannot_support_seagrass", &[729]);
/// `#minecraft:cannot_support_snow_layer`.
pub static CANNOT_SUPPORT_SNOW_LAYER: Tag =
    Tag::new(11, "minecraft:cannot_support_snow_layer", &[326, 578, 610]);
/// `#minecraft:cats_can_lie_on`.
pub static CATS_CAN_LIE_ON: Tag = Tag::new(
    12,
    "minecraft:cats_can_lie_on",
    &[
        119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134,
    ],
);
/// `#minecraft:cats_can_sit_on`.
pub static CATS_CAN_SIT_ON: Tag = Tag::new(
    13,
    "minecraft:cats_can_sit_on",
    &[
        119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 245, 253,
    ],
);
/// `#minecraft:causes_continuous_geyser_eruptions`.
pub static CAUSES_CONTINUOUS_GEYSER_ERUPTIONS: Tag =
    Tag::new(14, "minecraft:causes_continuous_geyser_eruptions", &[38]);
/// `#minecraft:causes_periodic_geyser_eruptions`.
pub static CAUSES_PERIODIC_GEYSER_ERUPTIONS: Tag =
    Tag::new(15, "minecraft:causes_periodic_geyser_eruptions", &[729]);
/// `#minecraft:convertible_to_mud`.
pub static CONVERTIBLE_TO_MUD: Tag = Tag::new(16, "minecraft:convertible_to_mud", &[9, 10, 1239]);
/// `#minecraft:copper`.
pub static COPPER: Tag = Tag::new(
    17,
    "minecraft:copper",
    &[1124, 1125, 1126, 1127, 1128, 1129, 1130, 1131],
);
/// `#minecraft:copper_chests`.
pub static COPPER_CHESTS: Tag = Tag::new(
    18,
    "minecraft:copper_chests",
    &[1198, 1199, 1200, 1201, 1202, 1203, 1204, 1205],
);
/// `#minecraft:copper_golem_statues`.
pub static COPPER_GOLEM_STATUES: Tag = Tag::new(
    19,
    "minecraft:copper_golem_statues",
    &[1206, 1207, 1208, 1209, 1210, 1211, 1212, 1213],
);
/// `#minecraft:coral_blocks`.
pub static CORAL_BLOCKS: Tag = Tag::new(20, "minecraft:coral_blocks", &[843, 844, 845, 846, 847]);
/// `#minecraft:cushion_uses_collision_shape`.
pub static CUSHION_USES_COLLISION_SHAPE: Tag = Tag::new(
    21,
    "minecraft:cushion_uses_collision_shape",
    &[437, 438, 439, 440, 530, 999],
);
/// `#minecraft:dirt`.
pub static DIRT: Tag = Tag::new(22, "minecraft:dirt", &[9, 10, 1239]);
/// `#minecraft:doors`.
pub static DOORS: Tag = Tag::new(
    23,
    "minecraft:doors",
    &[
        265, 308, 702, 703, 704, 705, 706, 707, 708, 709, 710, 711, 989, 990, 1166, 1167, 1168,
        1169, 1170, 1171, 1172, 1173,
    ],
);
/// `#minecraft:edible_for_sheep`.
pub static EDIBLE_FOR_SHEEP: Tag =
    Tag::new(24, "minecraft:edible_for_sheep", &[140, 141, 145, 146]);
/// `#minecraft:enables_bubble_column_drag_down`.
pub static ENABLES_BUBBLE_COLUMN_DRAG_DOWN: Tag =
    Tag::new(25, "minecraft:enables_bubble_column_drag_down", &[729]);
/// `#minecraft:enables_bubble_column_push_up`.
pub static ENABLES_BUBBLE_COLUMN_PUSH_UP: Tag =
    Tag::new(26, "minecraft:enables_bubble_column_push_up", &[335]);
/// `#minecraft:enchantment_power_provider`.
pub static ENCHANTMENT_POWER_PROVIDER: Tag =
    Tag::new(27, "minecraft:enchantment_power_provider", &[221]);
/// `#minecraft:enchantment_power_transmitter`.
pub static ENCHANTMENT_POWER_TRANSMITTER: Tag = Tag::new(
    28,
    "minecraft:enchantment_power_transmitter",
    &[
        0, 37, 38, 140, 141, 142, 143, 144, 145, 146, 147, 148, 240, 241, 325, 416, 417, 418, 579,
        615, 616, 733, 884, 885, 886, 959, 960, 972, 1233, 1238,
    ],
);
/// `#minecraft:fences`.
pub static FENCES: Tag = Tag::new(
    29,
    "minecraft:fences",
    &[
        333, 432, 692, 693, 694, 695, 696, 697, 698, 699, 700, 701, 979, 980,
    ],
);
/// `#minecraft:fire`.
pub static FIRE: Tag = Tag::new(30, "minecraft:fire", &[240, 241]);
/// `#minecraft:foxes_spawnable_on`.
pub static FOXES_SPAWNABLE_ON: Tag =
    Tag::new(31, "minecraft:foxes_spawnable_on", &[8, 10, 11, 325, 327]);
/// `#minecraft:frog_prefer_jump_to`.
pub static FROG_PREFER_JUMP_TO: Tag = Tag::new(32, "minecraft:frog_prefer_jump_to", &[424, 1235]);
/// `#minecraft:grows_crops`.
pub static GROWS_CROPS: Tag = Tag::new(33, "minecraft:grows_crops", &[252]);
/// `#minecraft:guarded_by_piglins`.
pub static GUARDED_BY_PIGLINS: Tag = Tag::new(
    34,
    "minecraft:guarded_by_piglins",
    &[
        44, 45, 50, 217, 245, 451, 523, 735, 736, 737, 738, 739, 740, 741, 742, 743, 744, 745, 746,
        747, 748, 749, 750, 751, 929, 1025, 1198, 1199, 1200, 1201, 1202, 1203, 1204, 1205, 1265,
    ],
);
/// `#minecraft:ice_melts_when_destroyed_above`.
pub static ICE_MELTS_WHEN_DESTROYED_ABOVE: Tag = Tag::new(
    35,
    "minecraft:ice_melts_when_destroyed_above",
    &[
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
        36, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60,
        61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83,
        84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104,
        105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122,
        123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 138, 149, 150, 151, 152,
        153, 154, 155, 156, 157, 158, 159, 160, 161, 162, 163, 164, 165, 166, 167, 168, 169, 170,
        171, 172, 173, 174, 175, 176, 177, 178, 179, 180, 181, 182, 183, 184, 185, 186, 187, 188,
        189, 190, 191, 192, 193, 194, 195, 196, 197, 198, 199, 217, 218, 219, 220, 221, 222, 223,
        224, 225, 226, 227, 228, 229, 230, 231, 232, 233, 234, 235, 236, 237, 242, 243, 244, 245,
        247, 248, 249, 250, 252, 253, 265, 268, 280, 281, 282, 283, 284, 285, 286, 287, 288, 289,
        290, 291, 292, 293, 294, 295, 296, 297, 298, 299, 300, 301, 302, 303, 304, 305, 307, 308,
        309, 310, 311, 312, 313, 314, 315, 316, 317, 318, 319, 320, 321, 326, 327, 328, 330, 332,
        333, 334, 335, 336, 337, 338, 343, 345, 346, 347, 349, 350, 351, 352, 353, 354, 355, 356,
        357, 358, 359, 360, 361, 362, 363, 364, 365, 366, 367, 368, 369, 370, 371, 372, 373, 374,
        375, 376, 377, 378, 379, 380, 381, 382, 383, 384, 385, 386, 387, 388, 389, 390, 391, 392,
        393, 394, 395, 396, 397, 398, 399, 400, 401, 402, 403, 404, 405, 406, 407, 408, 409, 410,
        411, 419, 420, 421, 422, 423, 425, 426, 427, 428, 429, 430, 431, 432, 433, 435, 436, 437,
        438, 439, 440, 442, 443, 444, 445, 448, 449, 450, 451, 454, 455, 456, 457, 458, 459, 460,
        461, 520, 521, 522, 523, 524, 525, 527, 528, 529, 530, 531, 532, 533, 534, 536, 537, 538,
        539, 540, 541, 542, 543, 544, 545, 546, 547, 548, 549, 550, 551, 552, 553, 554, 555, 556,
        557, 558, 559, 560, 561, 562, 563, 564, 565, 566, 567, 568, 569, 570, 571, 572, 573, 574,
        575, 576, 577, 578, 580, 581, 582, 583, 584, 585, 586, 587, 588, 589, 590, 591, 608, 609,
        610, 617, 618, 619, 620, 621, 622, 623, 624, 625, 626, 627, 628, 629, 630, 631, 632, 633,
        634, 635, 636, 637, 638, 639, 640, 641, 642, 643, 644, 645, 646, 647, 648, 649, 650, 651,
        652, 653, 654, 655, 656, 657, 658, 659, 660, 661, 662, 663, 664, 665, 666, 667, 668, 669,
        670, 671, 672, 673, 674, 675, 676, 677, 678, 679, 680, 681, 682, 683, 684, 685, 686, 687,
        688, 689, 690, 691, 692, 693, 694, 695, 696, 697, 698, 699, 700, 701, 702, 703, 704, 705,
        706, 707, 708, 709, 710, 711, 715, 716, 717, 718, 719, 724, 726, 727, 728, 729, 730, 731,
        732, 734, 735, 736, 737, 738, 739, 740, 741, 742, 743, 744, 745, 746, 747, 748, 749, 750,
        751, 752, 753, 754, 755, 756, 757, 758, 759, 760, 761, 762, 763, 764, 765, 766, 767, 768,
        769, 770, 771, 772, 773, 774, 775, 776, 777, 778, 779, 780, 781, 782, 783, 784, 785, 786,
        787, 788, 789, 790, 791, 792, 793, 794, 795, 796, 797, 798, 799, 800, 801, 802, 803, 804,
        805, 806, 807, 808, 809, 810, 811, 812, 813, 814, 815, 816, 817, 818, 819, 820, 821, 822,
        823, 824, 825, 826, 827, 828, 829, 830, 831, 834, 835, 836, 837, 838, 839, 840, 841, 842,
        843, 844, 845, 846, 847, 848, 849, 850, 851, 852, 858, 859, 860, 861, 862, 868, 869, 870,
        871, 872, 879, 880, 882, 887, 888, 889, 890, 891, 892, 893, 894, 895, 896, 897, 898, 899,
        900, 901, 902, 903, 904, 905, 906, 907, 908, 909, 910, 911, 912, 913, 914, 915, 916, 917,
        918, 919, 920, 921, 922, 923, 924, 925, 926, 928, 929, 930, 931, 932, 933, 934, 935, 936,
        937, 938, 939, 940, 941, 942, 943, 944, 945, 946, 947, 948, 949, 950, 952, 953, 954, 955,
        956, 958, 961, 962, 963, 964, 965, 967, 973, 974, 975, 976, 977, 978, 979, 980, 981, 982,
        983, 984, 985, 986, 989, 990, 995, 996, 997, 998, 999, 1000, 1001, 1002, 1003, 1004, 1005,
        1006, 1007, 1008, 1013, 1014, 1015, 1016, 1017, 1018, 1019, 1020, 1021, 1022, 1023, 1024,
        1025, 1026, 1027, 1028, 1030, 1031, 1032, 1033, 1051, 1052, 1053, 1054, 1055, 1056, 1057,
        1058, 1059, 1060, 1061, 1062, 1063, 1064, 1065, 1066, 1067, 1068, 1069, 1070, 1071, 1072,
        1073, 1074, 1075, 1076, 1077, 1078, 1079, 1080, 1081, 1082, 1083, 1084, 1085, 1086, 1087,
        1088, 1089, 1090, 1091, 1092, 1093, 1094, 1095, 1096, 1097, 1098, 1099, 1100, 1101, 1102,
        1103, 1104, 1105, 1106, 1107, 1108, 1109, 1110, 1111, 1112, 1113, 1114, 1115, 1116, 1118,
        1119, 1120, 1121, 1122, 1123, 1124, 1125, 1126, 1127, 1128, 1129, 1130, 1131, 1132, 1133,
        1134, 1135, 1136, 1137, 1138, 1139, 1140, 1141, 1142, 1143, 1144, 1145, 1146, 1147, 1148,
        1149, 1150, 1151, 1152, 1153, 1154, 1155, 1156, 1157, 1158, 1159, 1160, 1161, 1162, 1163,
        1164, 1165, 1166, 1167, 1168, 1169, 1170, 1171, 1172, 1173, 1174, 1175, 1176, 1177, 1178,
        1179, 1180, 1181, 1182, 1183, 1184, 1185, 1186, 1187, 1188, 1189, 1190, 1191, 1192, 1193,
        1194, 1195, 1196, 1197, 1198, 1199, 1200, 1201, 1202, 1203, 1204, 1205, 1214, 1215, 1216,
        1217, 1218, 1219, 1220, 1221, 1222, 1223, 1224, 1234, 1239, 1240, 1241, 1242, 1243, 1244,
        1245, 1246, 1247, 1248, 1249, 1250, 1251, 1252, 1253, 1254, 1255, 1256, 1257, 1258, 1259,
        1260, 1261, 1262, 1263, 1264, 1265, 1268, 1269, 1270, 1272, 1273, 1274, 1275, 1276, 1278,
    ],
);
/// `#minecraft:impermeable`.
pub static IMPERMEABLE: Tag = Tag::new(
    36,
    "minecraft:impermeable",
    &[
        110, 349, 350, 351, 352, 353, 354, 355, 356, 357, 358, 359, 360, 361, 362, 363, 364, 578,
        1116,
    ],
);
/// `#minecraft:leaves`.
pub static LEAVES: Tag = Tag::new(
    37,
    "minecraft:leaves",
    &[
        94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107,
    ],
);
/// `#minecraft:lightning_rods`.
pub static LIGHTNING_RODS: Tag = Tag::new(
    38,
    "minecraft:lightning_rods",
    &[1214, 1215, 1216, 1217, 1218, 1219, 1220, 1221],
);
/// `#minecraft:logs`.
pub static LOGS: Tag = Tag::new(
    39,
    "minecraft:logs",
    &[
        20, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 75, 76,
        77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 952, 953, 954, 955,
        961, 962, 963, 964,
    ],
);
/// `#minecraft:maintains_farmland`.
pub static MAINTAINS_FARMLAND: Tag = Tag::new(
    40,
    "minecraft:maintains_farmland",
    &[
        199, 202, 251, 412, 413, 414, 415, 419, 493, 494, 682, 683, 684, 685, 686, 687, 688, 689,
        690, 691, 720, 721, 723, 983, 984,
    ],
);
/// `#minecraft:mob_interactable_doors`.
pub static MOB_INTERACTABLE_DOORS: Tag = Tag::new(
    41,
    "minecraft:mob_interactable_doors",
    &[
        265, 702, 703, 704, 705, 706, 707, 708, 709, 710, 711, 989, 990, 1166, 1167, 1168, 1169,
        1170, 1171, 1172, 1173,
    ],
);
/// `#minecraft:nylium`.
pub static NYLIUM: Tag = Tag::new(42, "minecraft:nylium", &[956, 965]);
/// `#minecraft:overrides_mushroom_light_requirement`.
pub static OVERRIDES_MUSHROOM_LIGHT_REQUIREMENT: Tag = Tag::new(
    43,
    "minecraft:overrides_mushroom_light_requirement",
    &[11, 423, 956, 965],
);
/// `#minecraft:pale_oak_logs`.
pub static PALE_OAK_LOGS: Tag = Tag::new(44, "minecraft:pale_oak_logs", &[20, 58, 70, 91]);
/// `#minecraft:parrots_spawnable_on`.
pub static PARROTS_SPAWNABLE_ON: Tag = Tag::new(
    45,
    "minecraft:parrots_spawnable_on",
    &[
        0, 8, 20, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73,
        75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97,
        98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 952, 953, 954, 955, 961, 962, 963, 964,
    ],
);
/// `#minecraft:polar_bears_spawnable_on_alternate`.
pub static POLAR_BEARS_SPAWNABLE_ON_ALTERNATE: Tag =
    Tag::new(46, "minecraft:polar_bears_spawnable_on_alternate", &[326]);
/// `#minecraft:prevent_mob_spawning_inside`.
pub static PREVENT_MOB_SPAWNING_INSIDE: Tag = Tag::new(
    47,
    "minecraft:prevent_mob_spawning_inside",
    &[136, 137, 267, 535],
);
/// `#minecraft:prevents_nearby_leaf_decay`.
pub static PREVENTS_NEARBY_LEAF_DECAY: Tag = Tag::new(
    48,
    "minecraft:prevents_nearby_leaf_decay",
    &[
        20, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 75, 76,
        77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 952, 953, 954, 955,
        961, 962, 963, 964,
    ],
);
/// `#minecraft:rabbits_spawnable_on`.
pub static RABBITS_SPAWNABLE_ON: Tag =
    Tag::new(49, "minecraft:rabbits_spawnable_on", &[8, 39, 325, 327]);
/// `#minecraft:rails`.
pub static RAILS: Tag = Tag::new(50, "minecraft:rails", &[136, 137, 267, 535]);
/// `#minecraft:required_for_poplar_leaf_ambience`.
pub static REQUIRED_FOR_POPLAR_LEAF_AMBIENCE: Tag = Tag::new(
    51,
    "minecraft:required_for_poplar_leaf_ambience",
    &[51, 52, 53, 54, 55, 56, 57, 58, 59, 60],
);
/// `#minecraft:sand`.
pub static SAND: Tag = Tag::new(52, "minecraft:sand", &[39, 40, 41]);
/// `#minecraft:sculk_growth_inhibitors`.
pub static SCULK_GROWTH_INHIBITORS: Tag =
    Tag::new(53, "minecraft:sculk_growth_inhibitors", &[1118, 1123]);
/// `#minecraft:sculk_replaceable`.
pub static SCULK_REPLACEABLE: Tag = Tag::new(
    54,
    "minecraft:sculk_replaceable",
    &[
        1, 2, 4, 6, 8, 9, 10, 11, 39, 41, 42, 62, 115, 330, 334, 335, 336, 337, 423, 443, 537, 538,
        539, 540, 541, 542, 543, 544, 545, 546, 547, 548, 549, 550, 551, 552, 608, 649, 956, 965,
        1014, 1074, 1088, 1102, 1115, 1222, 1234, 1239, 1240, 1241, 1262, 1278,
    ],
);
/// `#minecraft:sculk_replaceable_world_gen`.
pub static SCULK_REPLACEABLE_WORLD_GEN: Tag = Tag::new(
    55,
    "minecraft:sculk_replaceable_world_gen",
    &[
        1, 2, 4, 6, 8, 9, 10, 11, 39, 41, 42, 62, 115, 330, 334, 335, 336, 337, 423, 443, 537, 538,
        539, 540, 541, 542, 543, 544, 545, 546, 547, 548, 549, 550, 551, 552, 608, 649, 956, 965,
        1014, 1074, 1088, 1102, 1115, 1222, 1234, 1239, 1240, 1241, 1242, 1246, 1250, 1254, 1259,
        1260, 1262, 1278,
    ],
);
/// `#minecraft:shears_extreme_breaking_speed`.
pub static SHEARS_EXTREME_BREAKING_SPEED: Tag = Tag::new(
    56,
    "minecraft:shears_extreme_breaking_speed",
    &[
        94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107,
    ],
);
/// `#minecraft:shears_major_breaking_speed`.
pub static SHEARS_MAJOR_BREAKING_SPEED: Tag = Tag::new(
    57,
    "minecraft:shears_major_breaking_speed",
    &[
        151, 152, 153, 154, 155, 156, 157, 158, 159, 160, 161, 162, 163, 164, 165, 166, 167, 168,
        169, 170, 171, 172, 173, 174, 175, 176, 177, 178, 179, 180, 181, 182, 183, 184, 185, 186,
        187, 188, 189, 190, 191, 192, 193, 194, 195, 196, 197, 198,
    ],
);
/// `#minecraft:shears_minor_breaking_speed`.
pub static SHEARS_MINOR_BREAKING_SPEED: Tag =
    Tag::new(58, "minecraft:shears_minor_breaking_speed", &[416, 417]);
/// `#minecraft:shulker_boxes`.
pub static SHULKER_BOXES: Tag = Tag::new(
    59,
    "minecraft:shulker_boxes",
    &[
        735, 736, 737, 738, 739, 740, 741, 742, 743, 744, 745, 746, 747, 748, 749, 750, 751,
    ],
);
/// `#minecraft:sniffer_egg_hatch_boost`.
pub static SNIFFER_EGG_HATCH_BOOST: Tag =
    Tag::new(60, "minecraft:sniffer_egg_hatch_boost", &[1234]);
/// `#minecraft:snow`.
pub static SNOW: Tag = Tag::new(61, "minecraft:snow", &[325, 327, 1117]);
/// `#minecraft:soul_fire_base_blocks`.
pub static SOUL_FIRE_BASE_BLOCKS: Tag =
    Tag::new(62, "minecraft:soul_fire_base_blocks", &[335, 336]);
/// `#minecraft:speeds_up_zombie_villager_curing`.
pub static SPEEDS_UP_ZOMBIE_VILLAGER_CURING: Tag = Tag::new(
    63,
    "minecraft:speeds_up_zombie_villager_curing",
    &[
        119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 391,
    ],
);
/// `#minecraft:speleothems`.
pub static SPELEOTHEMS: Tag = Tag::new(64, "minecraft:speleothems", &[1223, 1224]);
/// `#minecraft:support_override_cactus_flower`.
pub static SUPPORT_OVERRIDE_CACTUS_FLOWER: Tag =
    Tag::new(65, "minecraft:support_override_cactus_flower", &[252, 328]);
/// `#minecraft:support_override_snow_layer`.
pub static SUPPORT_OVERRIDE_SNOW_LAYER: Tag = Tag::new(
    66,
    "minecraft:support_override_snow_layer",
    &[335, 1003, 1240],
);
/// `#minecraft:supports_azalea`.
pub static SUPPORTS_AZALEA: Tag = Tag::new(
    67,
    "minecraft:supports_azalea",
    &[8, 9, 10, 11, 62, 252, 330, 423, 1234, 1239, 1240, 1278],
);
/// `#minecraft:supports_bamboo`.
pub static SUPPORTS_BAMBOO: Tag = Tag::new(
    68,
    "minecraft:supports_bamboo",
    &[
        8, 9, 10, 11, 39, 40, 41, 42, 43, 62, 423, 881, 882, 1234, 1239, 1240, 1278,
    ],
);
/// `#minecraft:supports_big_dripleaf`.
pub static SUPPORTS_BIG_DRIPLEAF: Tag = Tag::new(
    69,
    "minecraft:supports_big_dripleaf",
    &[8, 9, 10, 11, 62, 252, 330, 423, 1234, 1239, 1240],
);
/// `#minecraft:supports_cactus`.
pub static SUPPORTS_CACTUS: Tag = Tag::new(70, "minecraft:supports_cactus", &[39, 40, 41]);
/// `#minecraft:supports_chorus_flower`.
pub static SUPPORTS_CHORUS_FLOWER: Tag = Tag::new(71, "minecraft:supports_chorus_flower", &[443]);
/// `#minecraft:supports_chorus_plant`.
pub static SUPPORTS_CHORUS_PLANT: Tag = Tag::new(72, "minecraft:supports_chorus_plant", &[443]);
/// `#minecraft:supports_cocoa`.
pub static SUPPORTS_COCOA: Tag = Tag::new(73, "minecraft:supports_cocoa", &[54, 66, 78, 87]);
/// `#minecraft:supports_crimson_fungus`.
pub static SUPPORTS_CRIMSON_FUNGUS: Tag = Tag::new(
    74,
    "minecraft:supports_crimson_fungus",
    &[
        8, 9, 10, 11, 62, 252, 336, 423, 956, 965, 1234, 1239, 1240, 1278,
    ],
);
/// `#minecraft:supports_crimson_roots`.
pub static SUPPORTS_CRIMSON_ROOTS: Tag = Tag::new(
    75,
    "minecraft:supports_crimson_roots",
    &[
        8, 9, 10, 11, 62, 252, 336, 423, 956, 965, 1234, 1239, 1240, 1278,
    ],
);
/// `#minecraft:supports_crops`.
pub static SUPPORTS_CROPS: Tag = Tag::new(76, "minecraft:supports_crops", &[252]);
/// `#minecraft:supports_dry_vegetation`.
pub static SUPPORTS_DRY_VEGETATION: Tag = Tag::new(
    77,
    "minecraft:supports_dry_vegetation",
    &[
        8, 9, 10, 11, 39, 40, 41, 62, 252, 423, 537, 538, 539, 540, 541, 542, 543, 544, 545, 546,
        547, 548, 549, 550, 551, 552, 608, 1234, 1239, 1240, 1278,
    ],
);
/// `#minecraft:supports_frogspawn`.
pub static SUPPORTS_FROGSPAWN: Tag = Tag::new(78, "minecraft:supports_frogspawn", &[]);
/// `#minecraft:supports_hanging_mangrove_propagule`.
pub static SUPPORTS_HANGING_MANGROVE_PROPAGULE: Tag =
    Tag::new(79, "minecraft:supports_hanging_mangrove_propagule", &[102]);
/// `#minecraft:supports_lily_pad`.
pub static SUPPORTS_LILY_PAD: Tag = Tag::new(80, "minecraft:supports_lily_pad", &[326, 728]);
/// `#minecraft:supports_mangrove_propagule`.
pub static SUPPORTS_MANGROVE_PROPAGULE: Tag = Tag::new(
    81,
    "minecraft:supports_mangrove_propagule",
    &[8, 9, 10, 11, 62, 252, 330, 423, 1234, 1239, 1240, 1278],
);
/// `#minecraft:supports_melon_stem`.
pub static SUPPORTS_MELON_STEM: Tag = Tag::new(82, "minecraft:supports_melon_stem", &[252]);
/// `#minecraft:supports_melon_stem_fruit`.
pub static SUPPORTS_MELON_STEM_FRUIT: Tag = Tag::new(
    83,
    "minecraft:supports_melon_stem_fruit",
    &[8, 9, 10, 11, 62, 252, 423, 1234, 1239, 1240, 1278],
);
/// `#minecraft:supports_nether_sprouts`.
pub static SUPPORTS_NETHER_SPROUTS: Tag = Tag::new(
    84,
    "minecraft:supports_nether_sprouts",
    &[
        8, 9, 10, 11, 62, 252, 336, 423, 956, 965, 1234, 1239, 1240, 1278,
    ],
);
/// `#minecraft:supports_nether_wart`.
pub static SUPPORTS_NETHER_WART: Tag = Tag::new(85, "minecraft:supports_nether_wart", &[335]);
/// `#minecraft:supports_pumpkin_stem`.
pub static SUPPORTS_PUMPKIN_STEM: Tag = Tag::new(86, "minecraft:supports_pumpkin_stem", &[252]);
/// `#minecraft:supports_pumpkin_stem_fruit`.
pub static SUPPORTS_PUMPKIN_STEM_FRUIT: Tag = Tag::new(
    87,
    "minecraft:supports_pumpkin_stem_fruit",
    &[8, 9, 10, 11, 62, 252, 423, 1234, 1239, 1240, 1278],
);
/// `#minecraft:supports_small_dripleaf`.
pub static SUPPORTS_SMALL_DRIPLEAF: Tag =
    Tag::new(88, "minecraft:supports_small_dripleaf", &[330, 1234]);
/// `#minecraft:supports_sugar_cane`.
pub static SUPPORTS_SUGAR_CANE: Tag = Tag::new(
    89,
    "minecraft:supports_sugar_cane",
    &[8, 9, 10, 11, 39, 40, 41, 62, 423, 1234, 1239, 1240, 1278],
);
/// `#minecraft:supports_sugar_cane_adjacently`.
pub static SUPPORTS_SUGAR_CANE_ADJACENTLY: Tag =
    Tag::new(90, "minecraft:supports_sugar_cane_adjacently", &[728]);
/// `#minecraft:supports_vegetation`.
pub static SUPPORTS_VEGETATION: Tag = Tag::new(
    91,
    "minecraft:supports_vegetation",
    &[8, 9, 10, 11, 62, 252, 423, 1234, 1239, 1240, 1278],
);
/// `#minecraft:supports_warped_fungus`.
pub static SUPPORTS_WARPED_FUNGUS: Tag = Tag::new(
    92,
    "minecraft:supports_warped_fungus",
    &[
        8, 9, 10, 11, 62, 252, 336, 423, 956, 965, 1234, 1239, 1240, 1278,
    ],
);
/// `#minecraft:supports_warped_roots`.
pub static SUPPORTS_WARPED_ROOTS: Tag = Tag::new(
    93,
    "minecraft:supports_warped_roots",
    &[
        8, 9, 10, 11, 62, 252, 336, 423, 956, 965, 1234, 1239, 1240, 1278,
    ],
);
/// `#minecraft:supports_wither_rose`.
pub static SUPPORTS_WITHER_ROSE: Tag = Tag::new(
    94,
    "minecraft:supports_wither_rose",
    &[
        8, 9, 10, 11, 62, 252, 334, 335, 336, 423, 1234, 1239, 1240, 1278,
    ],
);
/// `#minecraft:trapdoors`.
pub static TRAPDOORS: Tag = Tag::new(
    95,
    "minecraft:trapdoors",
    &[
        365, 366, 367, 368, 369, 370, 371, 372, 373, 374, 375, 580, 981, 982, 1174, 1175, 1176,
        1177, 1178, 1179, 1180, 1181,
    ],
);
/// `#minecraft:triggers_ambient_dried_ghast_block_sounds`.
pub static TRIGGERS_AMBIENT_DRIED_GHAST_BLOCK_SOUNDS: Tag = Tag::new(
    96,
    "minecraft:triggers_ambient_dried_ghast_block_sounds",
    &[335, 336],
);
/// `#minecraft:underwater_bonemeals`.
pub static UNDERWATER_BONEMEALS: Tag = Tag::new(
    97,
    "minecraft:underwater_bonemeals",
    &[
        147, 853, 854, 855, 856, 857, 863, 864, 865, 866, 867, 873, 874, 875, 876, 877,
    ],
);
/// `#minecraft:unstable_bottom_center`.
pub static UNSTABLE_BOTTOM_CENTER: Tag = Tag::new(
    98,
    "minecraft:unstable_bottom_center",
    &[
        419, 682, 683, 684, 685, 686, 687, 688, 689, 690, 691, 983, 984,
    ],
);
/// `#minecraft:vibration_resonators`.
pub static VIBRATION_RESONATORS: Tag = Tag::new(99, "minecraft:vibration_resonators", &[1068]);
/// `#minecraft:villager_babies_can_jump_on_bed`.
pub static VILLAGER_BABIES_CAN_JUMP_ON_BED: Tag = Tag::new(
    100,
    "minecraft:villager_babies_can_jump_on_bed",
    &[
        119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134,
    ],
);
/// `#minecraft:villagers_can_sleep_on_bed`.
pub static VILLAGERS_CAN_SLEEP_ON_BED: Tag = Tag::new(
    101,
    "minecraft:villagers_can_sleep_on_bed",
    &[
        119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134,
    ],
);
/// `#minecraft:wall_corals`.
pub static WALL_CORALS: Tag = Tag::new(102, "minecraft:wall_corals", &[873, 874, 875, 876, 877]);
/// `#minecraft:wall_hanging_signs`.
pub static WALL_HANGING_SIGNS: Tag = Tag::new(
    103,
    "minecraft:wall_hanging_signs",
    &[
        293, 294, 295, 296, 297, 298, 299, 300, 301, 302, 303, 304, 305,
    ],
);
/// `#minecraft:wall_post_override`.
pub static WALL_POST_OVERRIDE: Tag = Tag::new(
    104,
    "minecraft:wall_post_override",
    &[
        238, 254, 255, 256, 257, 258, 259, 260, 261, 262, 263, 264, 269, 270, 271, 272, 273, 274,
        275, 276, 277, 278, 279, 307, 309, 310, 311, 312, 313, 314, 315, 316, 317, 318, 319, 322,
        329, 339, 341, 453, 524, 525, 617, 618, 619, 620, 621, 622, 623, 624, 625, 626, 627, 628,
        629, 630, 631, 632, 633, 634, 635, 636, 637, 638, 639, 640, 641, 642, 643, 644, 645, 646,
        647, 648, 977, 978, 991, 992, 993, 994, 1028,
    ],
);
/// `#minecraft:walls`.
pub static WALLS: Tag = Tag::new(
    105,
    "minecraft:walls",
    &[
        429, 460, 461, 914, 915, 916, 917, 918, 919, 920, 921, 922, 923, 924, 925, 926, 1016, 1024,
        1030, 1077, 1081, 1086, 1092, 1096, 1100, 1105, 1109, 1113, 1245, 1249, 1253, 1257,
    ],
);
/// `#minecraft:wither_summon_base_blocks`.
pub static WITHER_SUMMON_BASE_BLOCKS: Tag =
    Tag::new(106, "minecraft:wither_summon_base_blocks", &[335, 336]);
/// `#minecraft:wolves_spawnable_on`.
pub static WOLVES_SPAWNABLE_ON: Tag =
    Tag::new(107, "minecraft:wolves_spawnable_on", &[8, 10, 11, 325, 327]);
/// `#minecraft:wooden_fences`.
pub static WOODEN_FENCES: Tag = Tag::new(
    108,
    "minecraft:wooden_fences",
    &[
        333, 692, 693, 694, 695, 696, 697, 698, 699, 700, 701, 979, 980,
    ],
);
/// `#minecraft:wooden_shelves`.
pub static WOODEN_SHELVES: Tag = Tag::new(
    109,
    "minecraft:wooden_shelves",
    &[
        223, 224, 225, 226, 227, 228, 229, 230, 231, 232, 233, 234, 235,
    ],
);

/// Every tag, by slot.
static ALL: [&Tag; 110] = [
    &ALL_HANGING_SIGNS,
    &ANIMALS_SPAWNABLE_ON,
    &ANVIL,
    &BANNERS,
    &BARS,
    &BEDS,
    &CAMPFIRES,
    &CANDLE_CAKES,
    &CANDLES,
    &CANNOT_SUPPORT_KELP,
    &CANNOT_SUPPORT_SEAGRASS,
    &CANNOT_SUPPORT_SNOW_LAYER,
    &CATS_CAN_LIE_ON,
    &CATS_CAN_SIT_ON,
    &CAUSES_CONTINUOUS_GEYSER_ERUPTIONS,
    &CAUSES_PERIODIC_GEYSER_ERUPTIONS,
    &CONVERTIBLE_TO_MUD,
    &COPPER,
    &COPPER_CHESTS,
    &COPPER_GOLEM_STATUES,
    &CORAL_BLOCKS,
    &CUSHION_USES_COLLISION_SHAPE,
    &DIRT,
    &DOORS,
    &EDIBLE_FOR_SHEEP,
    &ENABLES_BUBBLE_COLUMN_DRAG_DOWN,
    &ENABLES_BUBBLE_COLUMN_PUSH_UP,
    &ENCHANTMENT_POWER_PROVIDER,
    &ENCHANTMENT_POWER_TRANSMITTER,
    &FENCES,
    &FIRE,
    &FOXES_SPAWNABLE_ON,
    &FROG_PREFER_JUMP_TO,
    &GROWS_CROPS,
    &GUARDED_BY_PIGLINS,
    &ICE_MELTS_WHEN_DESTROYED_ABOVE,
    &IMPERMEABLE,
    &LEAVES,
    &LIGHTNING_RODS,
    &LOGS,
    &MAINTAINS_FARMLAND,
    &MOB_INTERACTABLE_DOORS,
    &NYLIUM,
    &OVERRIDES_MUSHROOM_LIGHT_REQUIREMENT,
    &PALE_OAK_LOGS,
    &PARROTS_SPAWNABLE_ON,
    &POLAR_BEARS_SPAWNABLE_ON_ALTERNATE,
    &PREVENT_MOB_SPAWNING_INSIDE,
    &PREVENTS_NEARBY_LEAF_DECAY,
    &RABBITS_SPAWNABLE_ON,
    &RAILS,
    &REQUIRED_FOR_POPLAR_LEAF_AMBIENCE,
    &SAND,
    &SCULK_GROWTH_INHIBITORS,
    &SCULK_REPLACEABLE,
    &SCULK_REPLACEABLE_WORLD_GEN,
    &SHEARS_EXTREME_BREAKING_SPEED,
    &SHEARS_MAJOR_BREAKING_SPEED,
    &SHEARS_MINOR_BREAKING_SPEED,
    &SHULKER_BOXES,
    &SNIFFER_EGG_HATCH_BOOST,
    &SNOW,
    &SOUL_FIRE_BASE_BLOCKS,
    &SPEEDS_UP_ZOMBIE_VILLAGER_CURING,
    &SPELEOTHEMS,
    &SUPPORT_OVERRIDE_CACTUS_FLOWER,
    &SUPPORT_OVERRIDE_SNOW_LAYER,
    &SUPPORTS_AZALEA,
    &SUPPORTS_BAMBOO,
    &SUPPORTS_BIG_DRIPLEAF,
    &SUPPORTS_CACTUS,
    &SUPPORTS_CHORUS_FLOWER,
    &SUPPORTS_CHORUS_PLANT,
    &SUPPORTS_COCOA,
    &SUPPORTS_CRIMSON_FUNGUS,
    &SUPPORTS_CRIMSON_ROOTS,
    &SUPPORTS_CROPS,
    &SUPPORTS_DRY_VEGETATION,
    &SUPPORTS_FROGSPAWN,
    &SUPPORTS_HANGING_MANGROVE_PROPAGULE,
    &SUPPORTS_LILY_PAD,
    &SUPPORTS_MANGROVE_PROPAGULE,
    &SUPPORTS_MELON_STEM,
    &SUPPORTS_MELON_STEM_FRUIT,
    &SUPPORTS_NETHER_SPROUTS,
    &SUPPORTS_NETHER_WART,
    &SUPPORTS_PUMPKIN_STEM,
    &SUPPORTS_PUMPKIN_STEM_FRUIT,
    &SUPPORTS_SMALL_DRIPLEAF,
    &SUPPORTS_SUGAR_CANE,
    &SUPPORTS_SUGAR_CANE_ADJACENTLY,
    &SUPPORTS_VEGETATION,
    &SUPPORTS_WARPED_FUNGUS,
    &SUPPORTS_WARPED_ROOTS,
    &SUPPORTS_WITHER_ROSE,
    &TRAPDOORS,
    &TRIGGERS_AMBIENT_DRIED_GHAST_BLOCK_SOUNDS,
    &UNDERWATER_BONEMEALS,
    &UNSTABLE_BOTTOM_CENTER,
    &VIBRATION_RESONATORS,
    &VILLAGER_BABIES_CAN_JUMP_ON_BED,
    &VILLAGERS_CAN_SLEEP_ON_BED,
    &WALL_CORALS,
    &WALL_HANGING_SIGNS,
    &WALL_POST_OVERRIDE,
    &WALLS,
    &WITHER_SUMMON_BASE_BLOCKS,
    &WOLVES_SPAWNABLE_ON,
    &WOODEN_FENCES,
    &WOODEN_SHELVES,
];

#[cfg(test)]
mod tests {
    use super::*;
    use vanillite_data::block::ids;

    #[test]
    fn data_pack_tags_replace_the_built_in_ones() {
        assert_eq!(PlaceTags::default().contains(&FENCES, ids::STONE), None);
        assert!(FENCES.built_in.binary_search(&ids::OAK_FENCE.0).is_ok());
        let tags = HashMap::from([("minecraft:fences".to_owned(), vec![ids::STONE.0])]);
        let compiled = PlaceTags::from_tags(&tags);
        assert_eq!(compiled.contains(&FENCES, ids::STONE), Some(true));
        assert_eq!(compiled.contains(&FENCES, ids::OAK_FENCE), Some(false));
        // A tag the packs do not have is empty, like Vanilla.
        assert_eq!(compiled.contains(&BEDS, ids::RED_BED), Some(false));
    }
}
