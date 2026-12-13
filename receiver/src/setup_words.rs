//! Short, concrete words for the fallback password printed on a receiver card.
//! Four independent words plus four decimal digits give about 45 bits of entropy.
pub const WORDS: [&str; 256] = [
    "acorn", "amber", "apple", "apron", "arrow", "atlas", "bacon", "badge", "bagel", "baker",
    "basil", "beach", "beads", "beans", "beech", "berry", "birch", "birds", "bloom", "board",
    "boats", "boots", "bough", "bowls", "bread", "brick", "brook", "brush", "cabin", "cacao",
    "caddy", "camel", "candy", "canoe", "cards", "cargo", "cedar", "chalk", "chair", "charm",
    "chess", "chest", "chime", "chips", "cider", "cliff", "clock", "cloud", "clove", "coach",
    "coast", "cocoa", "comet", "coral", "couch", "craft", "crane", "crisp", "crown", "cubes",
    "curve", "daisy", "dance", "dates", "dawn", "delta", "denim", "depot", "diner", "disco",
    "docks", "doves", "drift", "drums", "dunes", "eagle", "earth", "easel", "ebony", "elbow",
    "ember", "entry", "fable", "fairy", "farms", "feast", "fence", "ferns", "field", "finch",
    "fjord", "flame", "flask", "fleet", "flint", "float", "flora", "flour", "flute", "foam",
    "folks", "forge", "frame", "frost", "fruit", "fudge", "gates", "gecko", "geese", "gems",
    "glass", "globe", "glove", "glow", "goats", "grain", "grape", "grass", "grove", "guava",
    "gulls", "harp", "haven", "hazel", "herbs", "heron", "hills", "honey", "horse", "hotel",
    "house", "icing", "igloo", "inlet", "ivory", "jelly", "jewel", "jolly", "juice", "kayak",
    "kites", "kiwi", "knots", "koala", "label", "lakes", "lamps", "lanes", "larch", "lark",
    "laser", "latte", "leaf", "lemon", "light", "lilac", "limes", "linen", "lions", "llama",
    "lodge", "lotus", "lunar", "lunch", "lynx", "magic", "maize", "mango", "maple", "marsh",
    "melon", "metal", "mills", "mint", "mocha", "moose", "moss", "moths", "mouse", "music",
    "nests", "night", "north", "notes", "oasis", "ocean", "olive", "onion", "opera", "orbit",
    "otter", "ovals", "owls", "panda", "paper", "parks", "pasta", "patch", "paths", "patio",
    "peach", "pearl", "pecan", "penny", "petal", "piano", "pines", "pizza", "plaid", "plane",
    "plant", "plate", "plums", "poems", "ponds", "poppy", "porch", "prism", "quail", "quilt",
    "radar", "radio", "rain", "raven", "reeds", "ridge", "river", "robin", "rocks", "roses",
    "rowan", "ruler", "sails", "salad", "sandy", "satin", "scoop", "seeds", "shade", "shell",
    "shore", "silk", "skies", "sleet", "slope", "snail", "snow", "solar", "soup", "spark", "spice",
    "spoon", "sprig", "stars", "steam", "stone",
];
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn password_words_fit_the_card_and_have_no_duplicates() {
        for (i, word) in WORDS.iter().enumerate() {
            assert!(word.len() <= 5);
            assert!(word.bytes().all(|b| b.is_ascii_lowercase()));
            assert!(!WORDS[..i].contains(word));
        }
    }
}
