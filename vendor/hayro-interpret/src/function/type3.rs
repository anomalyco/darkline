use crate::function::{Function, FunctionMemo, Interval, interpolate_f64, read_intervals};
use hayro_syntax::object::dict::keys::{BOUNDS, ENCODE, FUNCTIONS};
use hayro_syntax::object::{Array, Dict, MaybeRef, ObjectIdentifier};

/// A type 3 function (stitching function).
#[derive(Debug)]
pub(crate) struct Type3 {
    functions: Vec<Function>,
    bounds: Vec<f64>,
    encode: Vec<Interval>,
}

impl Type3 {
    /// Create a new type 3 function, returning it along with the maximum child subtree height.
    pub(crate) fn new(
        dict: &Dict<'_>,
        domain: Interval,
        depth: usize,
        memo: &mut FunctionMemo,
    ) -> Option<(Self, usize)> {
        let mut functions = Vec::new();
        let mut max_child_height = 0usize;
        let raw_functions = dict.get::<Array<'_>>(FUNCTIONS)?;
        for item in raw_functions.raw_iter() {
            let (func, height) = match item {
                MaybeRef::Ref(obj_ref) => {
                    let id: ObjectIdentifier = obj_ref.into();
                    if let Some(hit) = Function::lookup_memo(id, depth, memo) {
                        hit?
                    } else {
                        let resolved = raw_functions.resolve_ref(obj_ref)?;
                        Function::new_with_memo(&resolved, Some(id), depth, memo)?
                    }
                }
                MaybeRef::NotRef(obj) => Function::new_with_memo(&obj, None, depth, memo)?,
            };
            max_child_height = max_child_height.max(height);
            functions.push(func);
        }

        let num_outputs = functions.first().map(Function::num_outputs)?;

        if functions
            .iter()
            .any(|f| f.num_inputs() != 1 || f.num_outputs() != num_outputs)
        {
            return None;
        }

        let inner_bounds = dict
            .get::<Array<'_>>(BOUNDS)
            .map(|a| a.iter::<f64>().collect::<Vec<_>>())
            .unwrap_or_default();
        let encode = read_intervals(dict, ENCODE)?;

        if inner_bounds.len() != functions.len() - 1 || encode.len() != functions.len() {
            return None;
        }

        let mut bounds = vec![domain.min];
        bounds.extend(inner_bounds);
        bounds.push(domain.max);

        Some((
            Self {
                functions,
                bounds,
                encode,
            },
            max_child_height,
        ))
    }

    pub(crate) fn num_outputs(&self) -> usize {
        self.functions[0].num_outputs()
    }

    /// Evaluate the function with the given input.
    pub(crate) fn eval(&self, input: f64, output: &mut [f64]) -> Option<()> {
        let index = self.find_interval(input);
        let interval = Interval {
            min: self.bounds[index],
            max: self.bounds[index + 1],
        };

        self.functions[index].eval_f64(&[interval.map(input, self.encode[index])], output)
    }

    fn find_interval(&self, x: f64) -> usize {
        let inner = &self.bounds[1..self.bounds.len() - 1];

        if inner.first() == Some(&self.bounds[0]) && x == self.bounds[0] {
            return 0;
        }

        inner.partition_point(|bound| *bound <= x)
    }

    pub(crate) fn stitching_bounds(&self, budget: &mut usize) -> Option<Vec<f64>> {
        let inner = &self.bounds[1..self.bounds.len() - 1];
        // Charge 1 for visiting this Type 3 node plus each of its own inner bounds so a
        // high-fanout DAG cannot blow up either output size or recursion work.
        let cost = inner.len().checked_add(1)?;
        *budget = budget.checked_sub(cost)?;
        let mut stitching_bounds = inner.to_vec();

        for (index, function) in self.functions.iter().enumerate() {
            let (bounds_i_minus_1, bounds_i) = (self.bounds[index], self.bounds[index + 1]);
            let Interval {
                min: encode_min,
                max: encode_max,
            } = self.encode[index];

            if (encode_max - encode_min).abs() <= f64::EPSILON {
                continue;
            }

            for child_bound in function.stitching_bounds_f64(budget)? {
                let bound = interpolate_f64(
                    child_bound,
                    encode_min,
                    encode_max,
                    bounds_i_minus_1,
                    bounds_i,
                );
                let min_bound = bounds_i_minus_1.min(bounds_i);
                let max_bound = bounds_i_minus_1.max(bounds_i);
                if bound > min_bound && bound < max_bound {
                    stitching_bounds.push(bound);
                }
            }
        }

        stitching_bounds.sort_by(f64::total_cmp);
        stitching_bounds.dedup_by(|a, b| (*a - *b).abs() <= f64::EPSILON);

        Some(stitching_bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayro_syntax::object::{FromBytes, Object};

    #[test]
    fn simple() {
        let data = b"<<
  /FunctionType 3
  /Domain [-7 7]
  /Functions [
    << /FunctionType 2
       /Domain [0 1]
       /C0 [0.5 0.5 0.5]
       /C1 [0.5 0.5 0.5]
       /N 1
    >>
    << /FunctionType 2
       /Domain [0 1]
       /C0 [0.7 0.7 0.7]
       /C1 [0.7 0.7 0.7]
       /N 1
    >>
  ]
  /Bounds [0]
  /Encode [0 1 0 1]
>>";

        let dict = Object::from_bytes(data).unwrap();
        let function = Function::new(&dict).unwrap();

        assert_eq!(
            function.eval_one(&[-7.0]).unwrap().as_slice(),
            &[0.5, 0.5, 0.5]
        );
        assert_eq!(
            function.eval_one(&[-3.0]).unwrap().as_slice(),
            &[0.5, 0.5, 0.5]
        );
        assert_eq!(
            function.eval_one(&[-0.5]).unwrap().as_slice(),
            &[0.5, 0.5, 0.5]
        );
        assert_eq!(
            function.eval_one(&[0.0]).unwrap().as_slice(),
            &[0.7, 0.7, 0.7]
        );
        assert_eq!(
            function.eval_one(&[7.0]).unwrap().as_slice(),
            &[0.7, 0.7, 0.7]
        );
    }
}
