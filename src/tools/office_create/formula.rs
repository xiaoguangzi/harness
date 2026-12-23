//! Works out plain arithmetic in formulas, so that viewers which show stored
//! results instead of calculating, such as Quick Look, have something to show.

/// The value of a cell by its row and column, both counted from 0.
type Cells<'a> = &'a dyn Fn(usize, usize) -> Option<f64>;

/// The result of `formula`, or nothing if it takes more than arithmetic, sums
/// and averages, or refers to cells without a number.
pub(super) fn evaluate(formula: &str, cells: Cells) -> Option<f64> {
    let text: Vec<u8> = formula
        .trim()
        .trim_start_matches('=')
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'$')
        .collect();
    let mut parser = Parser {
        text: &text,
        at: 0,
        cells,
    };
    let value = parser.sum(0)?;
    (parser.at == text.len() && value.is_finite()).then_some(value)
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    cells: Cells<'a>,
}

impl Parser<'_> {
    fn next(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn take(&mut self, byte: u8) -> bool {
        let found = self.next() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn take_while(&mut self, test: fn(&u8) -> bool) -> &str {
        let start = self.at;
        while self.next().as_ref().is_some_and(test) {
            self.at += 1;
        }
        // Only ASCII passes the tests.
        std::str::from_utf8(&self.text[start..self.at]).unwrap_or_default()
    }

    fn sum(&mut self, depth: usize) -> Option<f64> {
        let mut value = self.product(depth)?;
        loop {
            if self.take(b'+') {
                value += self.product(depth)?;
            } else if self.take(b'-') {
                value -= self.product(depth)?;
            } else {
                return Some(value);
            }
        }
    }

    fn product(&mut self, depth: usize) -> Option<f64> {
        let mut value = self.factor(depth)?;
        loop {
            if self.take(b'*') {
                value *= self.factor(depth)?;
            } else if self.take(b'/') {
                value /= self.factor(depth)?;
            } else {
                return Some(value);
            }
        }
    }

    fn factor(&mut self, depth: usize) -> Option<f64> {
        if depth > 32 {
            return None;
        }
        let value = match self.next()? {
            b'-' => {
                self.at += 1;
                -self.factor(depth + 1)?
            }
            b'(' => {
                self.at += 1;
                let value = self.sum(depth + 1)?;
                self.take(b')').then_some(value)?
            }
            b if b.is_ascii_digit() || b == b'.' => self
                .take_while(|b| b.is_ascii_digit() || *b == b'.')
                .parse()
                .ok()?,
            b if b.is_ascii_alphabetic() => {
                let name = self
                    .take_while(u8::is_ascii_alphabetic)
                    .to_ascii_uppercase();
                if self.take(b'(') {
                    let values = self.arguments(depth + 1)?;
                    let sum: f64 = values.iter().sum();
                    match name.as_str() {
                        "SUM" => sum,
                        "AVERAGE" => sum / values.len() as f64,
                        _ => return None,
                    }
                } else {
                    let (row, column) = self.cell(&name)?;
                    (self.cells)(row, column)?
                }
            }
            _ => return None,
        };
        Some(if self.take(b'%') {
            value / 100.0
        } else {
            value
        })
    }

    /// The row and column of a reference whose letters have been read.
    fn cell(&mut self, letters: &str) -> Option<(usize, usize)> {
        let row: usize = self.take_while(u8::is_ascii_digit).parse().ok()?;
        if letters.is_empty() || letters.len() > 3 {
            return None;
        }
        let column = letters
            .bytes()
            .fold(0, |column, b| column * 26 + usize::from(b - b'A') + 1);
        Some((row.checked_sub(1)?, column - 1))
    }

    /// Ranges and expressions up to the closing bracket.
    fn arguments(&mut self, depth: usize) -> Option<Vec<f64>> {
        const MAX: usize = 10_000;
        let mut values = Vec::new();
        loop {
            let start = self.at;
            let letters = self
                .take_while(u8::is_ascii_alphabetic)
                .to_ascii_uppercase();
            let from = self.cell(&letters);
            if let Some((top, left)) = from
                && self.take(b':')
            {
                let letters = self
                    .take_while(u8::is_ascii_alphabetic)
                    .to_ascii_uppercase();
                let (bottom, right) = self.cell(&letters)?;
                let rows = (bottom + 1).checked_sub(top)?;
                let columns = (right + 1).checked_sub(left)?;
                if !(1..=MAX).contains(&rows.checked_mul(columns)?) {
                    return None;
                }
                for row in top..=bottom {
                    for column in left..=right {
                        values.push((self.cells)(row, column)?);
                    }
                }
            } else {
                self.at = start;
                values.push(self.sum(depth)?);
            }
            if self.take(b')') {
                return Some(values);
            }
            if !self.take(b',') {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::evaluate;

    #[test]
    fn arithmetic_is_worked_out() {
        // A1 = 2, B1 = 3, A2 = 10, and C1 holds text.
        let cells = |row, column| match (row, column) {
            (0, 0) => Some(2.0),
            (0, 1) => Some(3.0),
            (1, 0) => Some(10.0),
            _ => None,
        };
        for (formula, expected) in [
            ("A1*B1", Some(6.0)),
            ("=1 + $A$1 * (b1 - 1)", Some(5.0)),
            ("-A2/4+50%", Some(-2.0)),
            ("SUM(A1:A2)+AVERAGE(A1,A1:B1,3)", Some(14.5)),
            ("A1/0", None),
            ("A1*C1", None),
            ("SUM(A2:A1)", None),
            ("SUM(", None),
            ("IF(A1>1,1,2)", None),
            ("A1&B1", None),
            ("2^3", None),
            ("ÄA1", None),
            ("", None),
        ] {
            assert_eq!(evaluate(formula, &cells), expected, "{formula}");
        }
        assert_eq!(evaluate(&"(".repeat(100_000), &cells), None);
    }
}
