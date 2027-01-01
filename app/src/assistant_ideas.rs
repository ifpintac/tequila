//! What an empty chat offers: a few useful next steps for the scene that is
//! open, one click each.
//!
//! They are Tequila's own, worked out here from the scene - which parts have
//! no material yet, whether there is a label, how many views are saved -
//! so nothing is asked of an AI, and nothing leaves the computer, until one
//! is clicked. Clicking one sends its request as though it had been typed,
//! and what it does can be undone like any other.

use crate::icons::Icon;
use crate::theme::Hue;
use tequila_scene::document::{BackgroundMode, SceneDocument};
use tequila_scene::NodeId;

/// One thing to ask, as a card.
#[derive(Clone, Debug, PartialEq)]
pub struct Idea {
    pub icon: Icon,
    pub hue: Hue,
    pub title: String,
    /// What it comes to for this scene, in a line.
    pub detail: String,
    /// The message it sends.
    pub ask: String,
    /// What the model is told with it, so it need not look the parts up.
    pub context: String,
}

/// What of the scene the ideas go by.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The project's name, where it has been given one.
    pub name: Option<String>,
    /// How many parts can be seen.
    pub parts: usize,
    /// Those of them with no material, by name and id.
    pub bare: Vec<(String, u64)>,
    pub selected: Vec<(String, u64)>,
    /// The artwork printed on parts.
    pub labels: Vec<String>,
    /// Parts still called what a CAD program calls them: "Body 12".
    pub unnamed: Vec<String>,
    /// How many views are saved.
    pub cameras: usize,
    /// The background is a dark colour already.
    pub dark: bool,
    /// The product turns already.
    pub turning: bool,
}

/// Whether a part's name is one a program gave it rather than a person:
/// nothing but a word for "part", a number, or both.
fn program_named(name: &str) -> bool {
    const WORDS: [&str; 16] = ["body", "solid", "part", "mesh", "object", "shape", "component", "compound", "node", "surface", "brep", "geometry", "feature", "import", "imported", "extrude"];
    let mut words = name.split(|c: char| !c.is_alphabetic()).filter(|word| !word.is_empty()).map(str::to_lowercase).peekable();
    name.is_empty() || words.peek().is_none() || words.all(|word| WORDS.contains(&word.as_str()))
}

/// A name short enough for a line of a card.
fn short(name: &str) -> String {
    const LONGEST: usize = 26;
    let name = name.trim();
    if name.chars().count() <= LONGEST {
        return name.to_string();
    }
    format!("{}\u{2026}", name.chars().take(LONGEST - 1).collect::<String>().trim_end())
}

/// "Grille, Foot and 4 more".
fn some(names: &[(String, u64)]) -> String {
    let name = |at: usize| short(&names[at].0);
    match names.len() {
        0 => String::new(),
        1 => name(0),
        2 => format!("{} and {}", name(0), name(1)),
        n => format!("{}, {} and {} more", name(0), name(1), n - 2),
    }
}

/// Parts by name and id, for the model.
fn listed(names: &[(String, u64)]) -> String {
    const MOST: usize = 60;
    let mut list: Vec<String> = names.iter().take(MOST).map(|(name, id)| format!("{name} (id {id})")).collect();
    if names.len() > MOST {
        list.push(format!("and {} more", names.len() - MOST));
    }
    list.join(", ")
}

impl Facts {
    pub fn of(document: &SceneDocument, selected: impl Iterator<Item = NodeId>) -> Facts {
        let named = |node: &tequila_scene::tree::SceneNode| (node.name.clone(), node.id.0);
        let mut facts = Facts {
            name: Some(document.meta.name.trim()).filter(|name| !name.is_empty() && *name != "Untitled").map(str::to_string),
            selected: selected.filter_map(|id| document.tree.get(id)).map(named).collect(),
            cameras: document.cameras.len(),
            dark: document.environment.background == BackgroundMode::Color && document.environment.background_color.luminance() < 0.05,
            turning: document.animation.is_some(),
            ..Facts::default()
        };
        for node in document.tree.iter().filter(|node| node.mesh().is_some() && document.tree.is_effectively_visible(node.id)) {
            facts.parts += 1;
            if node.material.is_none() {
                facts.bare.push(named(node));
            }
            if program_named(&node.name) {
                facts.unnamed.push(node.name.clone());
            }
        }
        for (key, material) in document.materials.iter() {
            let labels = material.graph.decals.iter().filter(|label| label.enabled);
            // Only artwork that is on something.
            if labels.clone().next().is_some() && !document.tree.users_of_material(key).is_empty() {
                facts.labels.extend(labels.map(|label| label.name.clone()));
            }
        }
        facts
    }
}

/// The ideas for a scene, most useful first; the check before rendering
/// always the last.
pub fn ideas(facts: &Facts) -> Vec<Idea> {
    let idea = |icon, hue, title: &str, detail: String, ask: String| Idea { icon, hue, title: title.into(), detail, ask, context: String::new() };
    if facts.parts == 0 {
        return vec![
            idea(
                Icon::Light,
                Hue::Amber,
                "Set the stage",
                "A backdrop, soft light and a camera, ready for your model".into(),
                "Set up an empty photo studio for a small product: a seamless light grey backdrop, a large soft light from the left, a gentle rim light, and a three-quarter camera. I will bring my model in afterwards.".into(),
            ),
            idea(
                Icon::Material,
                Hue::Pink,
                "Make a material",
                "Brushed champagne aluminium, kept in your library".into(),
                "Make a brushed champagne aluminium, show it to me on a ball, and save it to my library.".into(),
            ),
            idea(
                Icon::Part,
                Hue::Green,
                "Build something simple",
                "A small speaker from basic shapes, to try things on".into(),
                "Build a small, simple speaker from basic shapes, with materials and light that suit it, so I have something to try things on.".into(),
            ),
            idea(
                Icon::Help,
                Hue::Blue,
                "What can you do?",
                "A short tour, with things worth asking".into(),
                "What can you do for me here? Give me a short tour with a few examples a product designer would ask for. Change nothing.".into(),
            ),
        ];
    }

    let mut out = Vec::new();
    let compare = "Keep each one as a Snapshot so I can compare them, and leave the scene as it is now when you are done.";
    if !facts.selected.is_empty() {
        let one = facts.selected.len() == 1;
        let title = if one { format!("Ideas for {}", short(&facts.selected[0].0)) } else { format!("Ideas for these {} parts", facts.selected.len()) };
        let what = if one { format!("the part I selected, {}", facts.selected[0].0) } else { format!("the {} parts I selected", facts.selected.len()) };
        out.push(Idea { context: format!("(Selected: {}.)", listed(&facts.selected)), ..idea(Icon::Pointer, Hue::Violet, &title, "Three materials that would suit what you selected".into(), format!("Show me three materials that would suit {what}. {compare}")) });
    }
    if !facts.bare.is_empty() {
        let n = facts.bare.len();
        let (title, what) = if n == 1 { ("Finish the bare part".to_string(), "One part has no material yet. Give it one that suits what it is".to_string()) } else { (format!("Finish {n} bare parts"), format!("{n} parts have no material yet. Give each one that suits what it is")) };
        out.push(Idea {
            context: format!("(Without a material: {}.)", listed(&facts.bare)),
            ..idea(Icon::Material, Hue::Pink, &title, format!("No material yet: {}", some(&facts.bare)), format!("{what}, going by the rest of the product, and tell me what you chose."))
        });
    }
    let product = facts.name.as_deref().map(short).unwrap_or_else(|| "this product".into());
    out.push(idea(Icon::Palette, Hue::Violet, "Three colour ideas", format!("For {product}, kept to compare side by side"), format!("Show me three colour ideas for this product. {compare}")));
    out.push(if facts.dark {
        idea(
            Icon::Sun,
            Hue::Amber,
            "Light it on clean white",
            "Bright and even, for a shop page".into(),
            "Light it on a clean white background, bright and even with a soft shadow under it, as for a shop page. Keep the camera where it is.".into(),
        )
    } else {
        idea(
            Icon::Light,
            Hue::Amber,
            "Light it for a dark hero shot",
            "Dark ground, a soft rim and one clear highlight".into(),
            "Light it for a dark hero shot: a nearly black background, a soft rim light along its edges, and one clear highlight on its best side. Keep the camera where it is.".into(),
        )
    });
    out.push(if facts.cameras < 4 {
        idea(
            Icon::Camera,
            Hue::Sky,
            "Set up five catalogue views",
            "Front, side, back, three-quarter and a close-up".into(),
            "Set up five catalogue views and save each as a camera: front, side, back, three-quarter and a close-up of the best detail. Keep the product well inside the picture, and finish on the view I have now.".into(),
        )
    } else {
        idea(
            Icon::Camera,
            Hue::Sky,
            "Find a close-up",
            format!("One more view beside the {} you have", facts.cameras),
            "Find a good close-up: low and near, on its best detail, with a little blur behind. Save it as a new camera and leave my other cameras as they are.".into(),
        )
    });
    if let Some(label) = facts.labels.first() {
        out.push(idea(
            Icon::Sticker,
            Hue::Orange,
            if facts.labels.len() == 1 { "Make the label read well" } else { "Make the labels read well" },
            format!("{}: size, place and finish", short(label)),
            "Look at the labels on this product, from the front and close up. If one is hard to read, too dark, too shiny or stretched, put it right, and tell me what you changed.".into(),
        ));
    }
    if facts.unnamed.len() >= 4 && facts.unnamed.len() * 3 > facts.parts {
        out.push(idea(
            Icon::Pencil,
            Hue::Slate,
            "Give the parts names",
            format!("{} are called things like \u{201c}{}\u{201d}", facts.unnamed.len(), short(&facts.unnamed[0])),
            "Give the parts clear names, going by their shape and where they are. Change nothing else.".into(),
        ));
    }
    if !facts.turning {
        out.push(idea(
            Icon::Turn,
            Hue::Green,
            "Turn it for a short film",
            "One slow turn, four seconds long".into(),
            "Set up a turntable: one slow, even turn of the product, four seconds long. Don't render it yet.".into(),
        ));
    }
    let look_for = match facts.bare.len() {
        0 => "Floating parts, missing materials, a logo too dark".to_string(),
        1 => "One bare part, and anything floating or too dark".into(),
        n => format!("{n} bare parts, and anything floating or too dark"),
    };
    out.push(idea(
        Icon::Checklist,
        Hue::Green,
        "Check it before I render",
        look_for,
        "Check the scene before I render: parts that float or cut into each other, missing materials, labels that are hard to read, areas that are too dark or burnt out, and the render settings. Look from a few sides. Change nothing: tell me what you would put right.".into(),
    ));
    out
}

/// The four on show, the `turn`th time others were asked for: three from
/// the list, going round it, and the last one always.
pub fn shown(ideas: &[Idea], turn: usize) -> Vec<Idea> {
    match ideas.split_last() {
        Some((last, rest)) if rest.len() > 3 => (0..3).map(|n| rest[(turn * 3 + n) % rest.len()].clone()).chain([last.clone()]).collect(),
        _ => ideas.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(facts: &Facts) -> Vec<String> {
        ideas(facts).into_iter().map(|idea| idea.title).collect()
    }

    #[test]
    fn an_empty_scene_is_offered_a_start() {
        let titles = titles(&Facts::default());
        assert_eq!(titles, ["Set the stage", "Make a material", "Build something simple", "What can you do?"]);
        assert_eq!(shown(&ideas(&Facts::default()), 3).len(), 4);
    }

    #[test]
    fn the_ideas_go_by_what_the_scene_has() {
        let named = |names: &[&str]| names.iter().enumerate().map(|(id, name)| (name.to_string(), id as u64)).collect::<Vec<_>>();
        let plain = Facts { parts: 5, cameras: 1, ..Facts::default() };
        assert_eq!(titles(&plain), ["Three colour ideas", "Light it for a dark hero shot", "Set up five catalogue views", "Turn it for a short film", "Check it before I render"]);

        let busy = Facts {
            name: Some("Headphones".into()),
            bare: named(&["Grille", "Foot", "Cap"]),
            selected: named(&["Shell R"]),
            labels: vec!["Logo.svg".into()],
            unnamed: vec!["Body 1".into(); 4],
            cameras: 6,
            dark: true,
            turning: true,
            ..plain
        };
        let ideas = ideas(&busy);
        let titles: Vec<&str> = ideas.iter().map(|idea| idea.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Ideas for Shell R", "Finish 3 bare parts", "Three colour ideas", "Light it on clean white", "Find a close-up", "Make the label read well", "Give the parts names", "Check it before I render"]
        );
        assert_eq!(ideas[1].detail, "No material yet: Grille, Foot and 1 more");
        assert_eq!(ideas[1].context, "(Without a material: Grille (id 0), Foot (id 1), Cap (id 2).)");
        assert!(ideas[2].detail.contains("Headphones"));
        assert!(ideas[7].detail.starts_with("3 bare parts"));

        // Others are the next three, and the check stays.
        let first: Vec<String> = shown(&ideas, 0).into_iter().map(|idea| idea.title).collect();
        let next: Vec<String> = shown(&ideas, 1).into_iter().map(|idea| idea.title).collect();
        assert_eq!(first, ["Ideas for Shell R", "Finish 3 bare parts", "Three colour ideas", "Check it before I render"]);
        assert_eq!(next, ["Light it on clean white", "Find a close-up", "Make the label read well", "Check it before I render"]);
        assert_eq!(shown(&ideas, 2).len(), 4);
    }

    #[test]
    fn a_name_a_program_gave_is_told_from_a_persons() {
        for name in ["Body 12", "SOLID", "Part__001", "mesh.004", "17", "", "Component-3 Body1", "Imported_Shape"] {
            assert!(program_named(name), "{name}");
        }
        for name in ["Shell R", "Body panel", "Foot", "Knob 3", "partition", "Geh\u{e4}use"] {
            assert!(!program_named(name), "{name}");
        }
    }

    #[test]
    fn a_long_name_is_cut_and_a_list_is_counted() {
        assert_eq!(short("Left headband cushion, outer seam"), "Left headband cushion, ou\u{2026}");
        let many: Vec<(String, u64)> = (0..70).map(|id| ("Rib".to_string(), id)).collect();
        assert!(listed(&many).ends_with("Rib (id 59), and 10 more"));
        assert_eq!(some(&many), "Rib, Rib and 68 more");
    }

    #[test]
    fn the_facts_are_read_from_the_scene() {
        let facts = Facts::of(&SceneDocument::default(), std::iter::empty());
        assert_eq!((facts.parts, facts.name.clone(), facts.bare.len()), (0, None, 0));
        let demo = tequila_scene::demo::demo_document(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        let first = demo.tree.iter().find(|node| node.mesh().is_some()).map(|node| node.id);
        let facts = Facts::of(&demo, first.into_iter());
        assert!(facts.parts > 0 && facts.selected.len() == 1);
        assert!(ideas(&facts)[0].title.starts_with("Ideas for "));
    }
}
