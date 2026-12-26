//! What each motherboard calls its fan headers.

/// From LibreHardwareMonitorLib (MPL-2.0); its form is described at its top.
const TABLE: &str = include_str!("../data/header-names.txt");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    pub text: String,
    /// False when the board has no such header, although the chip could drive one.
    pub present: bool,
    pub controllable: bool,
}

/// The motherboard as its firmware names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardName {
    pub maker: String,
    pub product: String,
}

impl BoardName {
    /// The maker by its short name, when it is a known one.
    fn known_maker(&self) -> Option<&'static str> {
        let maker = self.maker.trim().to_ascii_lowercase();
        [
            ("asustek", "ASUS"),
            ("asus", "ASUS"),
            ("micro-star international", "MSI"),
            ("msi", "MSI"),
            ("gigabyte", "Gigabyte"),
            ("asrock", "ASRock"),
            ("biostar", "Biostar"),
            ("elitegroup", "ECS"),
            ("ecs", "ECS"),
            ("shuttle", "Shuttle"),
            ("supermicro", "Supermicro"),
        ]
        .into_iter()
        .find(|(start, _)| maker.starts_with(start))
        .map(|(_, name)| name)
    }

    /// For people: "ASUS PRIME Z790-P".
    pub fn title(&self) -> String {
        let product = self.product.trim();
        match (self.known_maker(), product.is_empty()) {
            (Some(maker), false) => format!("{maker} {product}"),
            (Some(maker), true) => maker.into(),
            (None, false) => product.into(),
            (None, true) => "Unknown".into(),
        }
    }

    /// The names of the `count` headers on the board's chip with this key; `index` counts chips of the same kind.
    pub fn headers(&self, chip: &str, index: usize, count: usize) -> Vec<Name> {
        let row = self.row(chip, index);
        (0..count)
            .map(|number| {
                let text = row.and_then(|names| names.split('|').nth(number)).unwrap_or_default().trim();
                let shown = text.trim_start_matches('=');
                Name {
                    text: if shown.is_empty() { format!("Fan #{}", number + 1) } else { shown.into() },
                    present: text != "-",
                    controllable: text != "-" && !text.starts_with('='),
                }
            })
            .collect()
    }

    fn row(&self, chip: &str, index: usize) -> Option<&'static str> {
        let maker = self.known_maker()?;
        let mut here = false;
        let mut rows = Vec::new();
        for line in TABLE.lines() {
            if let Some(chips) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
                here = chips.split(' ').any(|name| name.eq_ignore_ascii_case(chip));
            } else if here && !line.starts_with('#') {
                let mut parts = line.split('\t');
                if let (Some(number), Some(by), Some(board), Some(names)) = (parts.next(), parts.next(), parts.next(), parts.next())
                    && by == maker
                    && let Ok(number) = number.parse::<usize>()
                {
                    rows.push((number, board, names));
                }
            }
        }
        // This very board before any other of the maker, and this very chip before the first one's names.
        let find =
            |board: &str, number: usize| rows.iter().find(|row| row.0 == number && row.1.eq_ignore_ascii_case(board)).map(|row| row.2);
        let product = self.product.trim();
        find(product, index).or_else(|| find(product, 0)).or_else(|| find("*", index)).or_else(|| find("*", 0))
    }
}

/// Never run below the pump's own minimum.
pub fn is_pump(name: &str) -> bool {
    name.to_lowercase().contains("pump") || name.contains("AIO")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(maker: &str, product: &str) -> BoardName {
        BoardName { maker: maker.into(), product: product.into() }
    }

    fn texts(names: &[Name]) -> Vec<&str> {
        names.iter().map(|name| name.text.as_str()).collect()
    }

    #[test]
    fn a_known_board_has_its_own_names() {
        let names = board("ASRock", "X870E Taichi").headers("nct6799d", 0, 7);
        assert_eq!(texts(&names[..5]), ["Chassis Fan #1", "CPU Fan #1", "CPU Fan #2", "AIO Pump", "Chassis Fan #2"]);
        assert!(names[..5].iter().all(|name| name.present && name.controllable));
        assert!(names[5..].iter().all(|name| !name.present && !name.controllable));
        let shown = board("ASUSTeK Computer INC.", "P8P67-M PRO").headers("nct6776f", 0, 5);
        assert_eq!((shown[1].text.as_str(), shown[1].present, shown[1].controllable), ("CPU Fan", true, false));
    }

    #[test]
    fn an_unknown_board_numbers_its_headers() {
        for (board, chip) in [
            (board("Somebody", "X870E Taichi"), "nct6799d"),
            (board("ASRock", "No Such Board"), "nct610xd"),
            (BoardName::default(), "it8689e"),
        ] {
            let names = board.headers(chip, 0, 3);
            assert_eq!(texts(&names), ["Fan #1", "Fan #2", "Fan #3"]);
            assert!(names.iter().all(|name| name.present && name.controllable));
        }
    }

    #[test]
    fn boards_are_named_by_the_makers_short_name() {
        assert_eq!(board("ASUSTeK COMPUTER INC.", "PRIME Z790-P ").title(), "ASUS PRIME Z790-P");
        assert_eq!(board("Micro-Star International Co., Ltd.", "MAG B650").title(), "MSI MAG B650");
        assert_eq!(board("Gigabyte Technology Co., Ltd.", "").title(), "Gigabyte");
        assert_eq!(board("Somebody", "Board 1").title(), "Board 1");
        assert_eq!(BoardName::default().title(), "Unknown");
    }

    #[test]
    fn every_row_of_the_table_can_be_found() {
        let (mut chip, mut rows) = ("", 0);
        for line in TABLE.lines().filter(|line| !line.starts_with('#') && !line.is_empty()) {
            if let Some(chips) = line.strip_prefix('[') {
                chip = chips.trim_end_matches(']').split(' ').next().unwrap();
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            let [index, maker, product, names] = parts[..] else { panic!("{line}") };
            assert_eq!(names.split('|').count(), 8, "{line}");
            let found = board(maker, product).row(chip, index.parse().unwrap());
            assert!(found.is_some(), "{line}");
            rows += 1;
        }
        assert_eq!(rows, 225);
    }

    #[test]
    fn pumps_are_known_by_name() {
        for (name, pump) in
            [("CPU Fan #2 / Pump", true), ("AIO Pump", true), ("AIO", true), ("W_PUMP+", true), ("Chassis Fan", false), ("Radio", false)]
        {
            assert_eq!(is_pump(name), pump, "{name}");
        }
    }
}
