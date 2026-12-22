//! The command-table generator. Each `Variant: method(args) -> Ret;` line yields
//! a `Request` variant, a `Response` variant, a `Dispatch` method, and a client
//! method; the table itself is instantiated where its argument and result types
//! are in scope, because this crate depends on nothing but `serde`.

/// Generates `Request`, `Response`, `Dispatch`, and `impl $client` from one
/// line per command. `$client` supplies
/// `async fn call(&self, Request) -> Result<Response, WireError>`.
///
/// Both enums are externally tagged (`{"echo":{"text":"hi"}}` in, `{"echo":"HI"}`
/// out), so a large body deserializes straight into its type rather than
/// through serde's buffered `Content`. Streaming commands are not expressible
/// here yet.
#[macro_export]
macro_rules! commands {
    (
        client = $client:ident;
        $( $variant:ident : $method:ident ( $( $arg:ident : $ty:ty ),* $(,)? ) -> $ret:ty ; )*
    ) => {
        // One variant per command means the largest body sizes the enum; both
        // are transient values that are never boxed into anything long-lived.
        #[expect(clippy::large_enum_variant)]
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum Request {
            $( $variant { $( $arg: $ty ),* }, )*
        }

        impl Request {
            pub fn command(&self) -> &'static str {
                match self {
                    $( Request::$variant { .. } => stringify!($method), )*
                }
            }
        }

        #[expect(clippy::large_enum_variant)]
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum Response {
            $( $variant($ret), )*
        }

        impl Response {
            pub fn command(&self) -> &'static str {
                match self {
                    $( Response::$variant(_) => stringify!($method), )*
                }
            }
        }

        // Bodies carry API keys, keystrokes, prompts and settings, so `{:?}`
        // names the command and nothing else.
        impl ::core::fmt::Debug for Request {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_struct(self.command()).finish_non_exhaustive()
            }
        }

        impl ::core::fmt::Debug for Response {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_struct(self.command()).finish_non_exhaustive()
            }
        }

        pub trait Dispatch {
            $(
                fn $method(
                    &self,
                    $( $arg: $ty ),*
                ) -> impl ::core::future::Future<Output = ::core::result::Result<$ret, $crate::WireError>> + Send;
            )*

            fn dispatch(
                &self,
                request: Request,
            ) -> impl ::core::future::Future<Output = ::core::result::Result<Response, $crate::WireError>> + Send
            where
                Self: Sync,
            {
                // WHY: one async match would hold every command's future in its poll frame, over 1 MB unoptimized, and overflow a 2 MiB worker stack; built here, only the boxed arm is polled.
                type Command<'a> = ::core::pin::Pin<::std::boxed::Box<
                    dyn ::core::future::Future<Output = ::core::result::Result<Response, $crate::WireError>> + Send + 'a,
                >>;
                match request {
                    $( Request::$variant { $( $arg ),* } => (move || -> Command<'_> {
                        ::std::boxed::Box::pin(async move { self.$method($( $arg ),*).await.map(Response::$variant) })
                    })(), )*
                }
            }
        }

        impl $client {
            $(
                pub async fn $method(
                    &self,
                    $( $arg: $ty ),*
                ) -> ::core::result::Result<$ret, $crate::WireError> {
                    match self.call(Request::$variant { $( $arg ),* }).await? {
                        Response::$variant(value) => Ok(value),
                        other => Err($crate::WireError::protocol(format!(
                            "{} was answered with a {} response",
                            stringify!($method),
                            other.command()
                        ))),
                    }
                }
            )*
        }
    };
}
