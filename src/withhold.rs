//! What the counts of an anonymous form may show. One place decides it, for the screen, the operations and the exports:
//! a group (the people who share a department, or an answer) of fewer than the minimum is never shown, and a withheld
//! cell cannot be found again by subtraction. A cell is withheld when it counts fewer than the minimum but more than none;
//! a row's or column's total is shown only when none of its cells is withheld, or at least two are (a single withheld cell
//! would be the total less the rest), and never when the total itself is under the minimum.

use serde_json::Value;

/// A cross-tab as it may be shown: `None` is withheld.
#[derive(Debug, PartialEq)]
pub struct Table {
    pub cells: Vec<Vec<Option<i64>>>,
    pub row_totals: Vec<Option<i64>>,
    pub column_totals: Vec<Option<i64>>,
}

/// `raw` counts per row and column, under `min` (none: nothing is withheld).
pub fn table(raw: &[Vec<i64>], min: Option<i64>) -> Table {
    let small = |n: i64| min.is_some_and(|m| n > 0 && n < m);
    let cells: Vec<Vec<Option<i64>>> = raw.iter().map(|r| r.iter().map(|n| if small(*n) { None } else { Some(*n) }).collect()).collect();
    let columns = raw.first().map_or(0, Vec::len);
    let shown = |withheld: usize, total: i64| (withheld != 1 && !small(total)).then_some(total);
    let row_totals = raw.iter().zip(&cells).map(|(r, c)| shown(c.iter().filter(|x| x.is_none()).count(), r.iter().sum())).collect();
    let column_totals = (0..columns).map(|j| shown(cells.iter().filter(|r| r[j].is_none()).count(), raw.iter().map(|r| r[j]).sum())).collect();
    Table { cells, row_totals, column_totals }
}

const DERIVED: [&str; 7] = ["percent", "average", "nps", "sum", "min", "max", "answered"];

fn walk(v: &mut Value, min: i64, withheld: &mut usize) {
    match v {
        Value::Object(m) => {
            if m.get("count").and_then(Value::as_i64).is_some_and(|n| n > 0 && n < min) {
                m.insert("count".into(), Value::Null);
                *withheld += 1;
            }
            for child in m.values_mut() {
                walk(child, min, withheld);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|c| walk(c, min, withheld)),
        _ => {}
    }
}

fn strip(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for k in DERIVED {
                if m.contains_key(k) {
                    m.insert(k.into(), Value::Null);
                }
            }
            m.remove("skipped");
            m.values_mut().for_each(strip);
        }
        Value::Array(a) => a.iter_mut().for_each(strip),
        _ => {}
    }
}

/// The per-question counts of a narrowed result of an anonymous form: each count under `min` is withheld, and in a
/// question that withheld any, everything the withheld count could be worked out from (shares, the number answered,
/// averages) goes with it.
pub fn questions(list: &mut [Value], min: i64) {
    for q in list {
        let mut withheld = 0;
        walk(q, min, &mut withheld);
        if withheld > 0 {
            strip(q);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_withheld_cell_cannot_be_found_by_subtraction() {
        // One cell of one is withheld: its row total and its column total go too.
        let t = table(&[vec![6, 1], vec![6, 0]], Some(5));
        assert_eq!(t.cells, vec![vec![Some(6), None], vec![Some(6), Some(0)]]);
        assert_eq!((t.row_totals, t.column_totals), (vec![None, Some(6)], vec![Some(12), None]));
        // Two in one row: that row's total is shown (it is the two together), unless it is under the minimum itself.
        let t = table(&[vec![2, 2, 9], vec![9, 9, 9]], Some(5));
        assert_eq!(t.row_totals, vec![Some(13), Some(27)]);
        assert_eq!(t.column_totals, vec![None, None, Some(18)], "each of those columns withheld one");
        assert_eq!(table(&[vec![2, 1]], Some(5)).row_totals, vec![None], "three together are still under the minimum");
        assert_eq!(table(&[vec![2, 1]], None).row_totals, vec![Some(3)], "a form that names its people withholds nothing");
    }

    #[test]
    fn a_question_that_withholds_a_count_loses_what_it_could_be_found_from() {
        let mut q = vec![
            json!({"key": "a", "answered": 7, "average": "4", "options": [{"option": "x", "count": 6, "percent": "85.71"}, {"option": "y", "count": 1, "percent": "14.29"}]}),
            json!({"key": "b", "answered": 9, "options": [{"option": "x", "count": 9, "percent": "100"}]}),
        ];
        questions(&mut q, 5);
        assert_eq!(q[0]["options"][1], json!({"option": "y", "count": null, "percent": null}));
        assert_eq!((q[0]["answered"].clone(), q[0]["average"].clone(), q[0]["options"][0]["percent"].clone()), (Value::Null, Value::Null, Value::Null));
        assert_eq!((q[1]["answered"].clone(), q[1]["options"][0]["count"].clone()), (json!(9), json!(9)), "a question that withheld nothing is as it was");
    }
}
