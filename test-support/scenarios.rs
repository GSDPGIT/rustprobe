//! Register independent cases with the normal Rust harness. Each fixture is
//! evaluated inside its test, after the requested Tokio clock has started.
//! Helpers live in the module; no database or runtime is shared across cases.
macro_rules! scenarios {
    (@case [$test:meta] [$($modifier:tt)*] $name:ident $body:block) => {
        #[$test]
        $($modifier)* fn $name() -> anyhow::Result<()> {
            $body
            anyhow::Ok(())
        }
    };
    // Dependency-free crates use the ordinary infallible harness.
    (@run unit $name:ident $body:block) => {
        #[test]
        fn $name() $body
    };
    (@run check $name:ident $body:block) => {
        scenarios!(@case [test] [] $name $body);
    };
    (@run task $name:ident $body:block) => {
        scenarios!(@case [tokio::test] [async] $name $body);
    };
    (@run paused $name:ident $body:block) => {
        scenarios!(@case [tokio::test(start_paused = true)] [async] $name $body);
    };
    (@group $mode:ident ($binding:pat = $init:expr) { $($name:ident $body:block)+ }) => {
        $(scenarios!(@run $mode $name {
            let $binding = $init;
            $body
        });)+
    };
    (@group $mode:ident { $($name:ident $body:block)+ }) => {
        $(scenarios!(@run $mode $name $body);)+
    };
    ($(#[$module_attr:meta])* $(shared { $($helper:item)* })? $(@$mode:ident $(($binding:pat = $init:expr))? {
        $($name:ident $body:block)+
    })+) => {
        #[cfg(test)]
        $(#[$module_attr])*
        mod spec_tests {
            use super::*;

            $($($helper)*)?
            $(
                scenarios!(@group $mode $(($binding = $init))? { $($name $body)+ });
            )+
        }
    };
}
