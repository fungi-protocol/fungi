use std::convert::Infallible;

use crate::{
    selection::InputSelection,
    self_spend::{SelfSpendSelection, SelfSpendSelector},
};

/// Returns the whole surplus as one self-spend output.
pub struct SingleOutputSelfSpendSelector;

impl crate::sealed::Sealed for SingleOutputSelfSpendSelector {}

impl SelfSpendSelector for SingleOutputSelfSpendSelector {
    fn select(&self, request: &InputSelection) -> Result<SelfSpendSelection, Self::Error> {
        Ok(SelfSpendSelection(vec![request.surplus]))
    }

    type Error = Infallible;
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::Amount;

    #[test]
    fn returns_the_surplus_as_one_output() {
        let request = InputSelection {
            selected_inputs: vec![],
            surplus: Amount::from_sat(1_000),
        };

        assert_eq!(
            SingleOutputSelfSpendSelector.select(&request),
            Ok(SelfSpendSelection(vec![Amount::from_sat(1_000)]))
        );
    }
}
