//! The min/max pair: the unit of decimated data.

/// Minimum and maximum of a set of samples.
///
/// `#[repr(C)]` fixes the memory layout to `min` then `max` (8 bytes), so a
/// `&[MinMax]` can later be uploaded to the GPU as-is.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct MinMax {
    /// Smallest value.
    pub min: f32,
    /// Largest value.
    pub max: f32,
}

impl MinMax {
    /// The empty set: `min > max`. Merging anything into it gives that thing.
    pub const EMPTY: MinMax = MinMax {
        min: f32::INFINITY,
        max: f32::NEG_INFINITY,
    };

    /// Adds one value. `NaN`s are ignored (`f32::min` returns the other
    /// operand), so a dropout shows as a gap rather than poisoning the column.
    #[inline]
    pub fn include(self, x: f32) -> MinMax {
        MinMax {
            min: self.min.min(x),
            max: self.max.max(x),
        }
    }

    /// Combines two pairs.
    #[inline]
    pub fn merge(self, o: MinMax) -> MinMax {
        MinMax {
            min: self.min.min(o.min),
            max: self.max.max(o.max),
        }
    }

    /// `true` if no value has been included.
    #[inline]
    pub fn is_empty(self) -> bool {
        // `include`/`merge` never store NaN, so a plain comparison is enough.
        self.min > self.max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn include_merge_and_empty() {
        assert!(MinMax::EMPTY.is_empty());
        let a = MinMax::EMPTY.include(3.0).include(-1.0).include(f32::NAN);
        assert_eq!(
            a,
            MinMax {
                min: -1.0,
                max: 3.0
            }
        );
        assert!(!a.is_empty());
        assert_eq!(a.merge(MinMax::EMPTY), a);
        assert_eq!(MinMax::EMPTY.merge(a), a);
        assert!(MinMax::EMPTY.include(f32::NAN).is_empty());
    }
}
