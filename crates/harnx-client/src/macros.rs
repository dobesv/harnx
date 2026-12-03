#[macro_export]
macro_rules! register_client {
    (
        $(($module:ident, $name:literal, $config:ident, $client:ident),)+
    ) => {
        $(
            pub mod $module;
        )+
        $(
            use harnx_core::provider_config::$module::$config;
        )+

        #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
        #[serde(tag = "type")]
        pub enum ClientConfig {
            $(
                #[serde(rename = $name)]
                $config($config),
            )+
            #[serde(other)]
            Unknown,
        }

        impl ClientConfig {
            /// Returns the canonical serde `type` tag for this client
            /// (e.g. `openai`, `claude`), or `""` for `Unknown`. Generated
            /// from the same `$name` token as `#[serde(rename)]` so the tag
            /// and this accessor cannot drift.
            pub fn type_name(&self) -> &'static str {
                match self {
                    $( ClientConfig::$config(_) => $name, )+
                    ClientConfig::Unknown => "",
                }
            }

            /// Every `type` a client file may name.
            pub const TYPE_NAMES: &'static [&'static str] = &[$($name,)+];

            /// Deserialize the config of the client type `type_name` straight
            /// into its provider struct. The tagged enum buffers a file's keys
            /// before picking a variant, so a deserializer wrapping it never
            /// sees them; this one does. The provider structs have no `type`
            /// field, so a wrapper that reports ignored keys reports `type`
            /// too. `None` for a type no client has.
            pub fn deserialize_as<'de, D: serde::Deserializer<'de>>(
                type_name: &str,
                deserializer: D,
            ) -> Option<Result<Self, D::Error>> {
                match type_name {
                    $(
                        $name => Some(
                            <$config as serde::Deserialize>::deserialize(deserializer)
                                .map(ClientConfig::$config),
                        ),
                    )+
                    _ => None,
                }
            }
        }

        $(
            #[derive(Debug)]
            pub struct $client {
                config: $config,
                model: $crate::Model,
            }

            impl $client {
                pub const NAME: &'static str = $name;

                /// Test-only constructor for integration tests.
                /// Creates a client directly from config and model without requiring the init() path.
                pub fn from_config_for_test(config: $config, model: $crate::Model) -> Self {
                    Self { config, model }
                }

                pub fn init(clients: &[ClientConfig], model: &$crate::Model) -> Option<Box<dyn Client>> {
                    let config = clients.iter().find_map(|client_config| {
                        if let ClientConfig::$config(c) = client_config {
                            if Self::name(c) == model.client_name() {
                                return Some(c.clone())
                            }
                        }
                        None
                    })?;

                    Some(Box::new(Self {
                        config,
                        model: model.clone(),
                    }))
                }

                pub fn list_models(local_config: &$config) -> Vec<Model> {
                    let client_name = Self::name(local_config);
                    $crate::models_for_client_config($crate::ClientModelSources {
                        client_type: $name,
                        client_name,
                        model_catalog: local_config.model_catalog.as_deref(),
                        local_models: &local_config.models,
                        system_prompt_prefix: local_config.system_prompt_prefix.as_deref(),
                    })
                }

                pub fn name(local_config: &$config) -> &str {
                    &local_config.name
                }
            }

        )+

        /// Core client dispatch. The host (harnx) may wrap this with
        /// additional behaviors (e.g., a test-only override that returns
        /// a mock client) before calling it.
        pub fn init_client(clients: &[ClientConfig], model: &$crate::Model) -> anyhow::Result<Box<dyn Client>> {
            None
            $(.or_else(|| $client::init(clients, model)))+
            .ok_or_else(|| {
                anyhow::anyhow!("Invalid model '{}'", model.id())
            })
        }

        pub fn list_client_types() -> Vec<&'static str> {
            let mut client_types: Vec<_> = vec![$($client::NAME,)+];
            client_types.extend($crate::OPENAI_COMPATIBLE_PROVIDERS.iter().map(|(name, _)| *name));
            client_types
        }

        /// Return the effective names from the current client configuration.
        ///
        /// The names are recomputed and returned as owned values so configuration
        /// reloads are reflected immediately.
        pub fn list_client_names(clients: &[ClientConfig]) -> Vec<String> {
            clients
                .iter()
                .flat_map(|v| match v {
                    $(ClientConfig::$config(c) => vec![$client::name(c).to_string()],)+
                    ClientConfig::Unknown => vec![],
                })
                .collect()
        }

        /// Return every model from the current client configuration.
        ///
        /// The models are recomputed and returned as owned values so configuration
        /// reloads are reflected immediately.
        pub fn list_all_models(clients: &[ClientConfig]) -> Vec<$crate::Model> {
            clients
                .iter()
                .flat_map(|v| match v {
                    $(ClientConfig::$config(c) => $client::list_models(c),)+
                    ClientConfig::Unknown => vec![],
                })
                .collect()
        }

        /// Return owned models of `model_type` from the current client configuration.
        pub fn list_models(clients: &[ClientConfig], model_type: $crate::ModelType) -> Vec<$crate::Model> {
            list_all_models(clients).into_iter().filter(|v| v.model_type() == model_type).collect()
        }

        /// All provider `PROMPTS` lists, paired with each client's public
        /// `NAME`. Used by harnx's `create_client_config` dispatcher to
        /// drive the interactive provider setup flow without requiring
        /// the client layer to depend on `inquire`/spinner UI crates.
        pub fn client_prompts() -> &'static [(&'static str, &'static [$crate::PromptAction<'static>])] {
            &[
                $(
                    ($client::NAME, &$client::PROMPTS),
                )+
            ]
        }
    };
}

#[macro_export]
macro_rules! client_common_fns {
    () => {
        fn extra_config(&self) -> Option<&$crate::ExtraConfig> {
            self.config.extra.as_ref()
        }

        fn patches_config(&self) -> Option<&$crate::RequestPatches> {
            self.config.patches.as_ref()
        }

        fn name(&self) -> &str {
            Self::name(&self.config)
        }

        fn provider_name(&self) -> Option<&'static str> {
            Some($crate::semconv_provider_name(Self::NAME))
        }

        fn model(&self) -> &Model {
            &self.model
        }

        fn model_mut(&mut self) -> &mut Model {
            &mut self.model
        }
    };
}

#[macro_export]
macro_rules! impl_client_trait {
    (
        $client:ident,
        ($prepare_chat_completions:path, $chat_completions:path, $chat_completions_streaming:path),
        ($prepare_embeddings:path, $embeddings:path),
        ($prepare_rerank:path, $rerank:path),
    ) => {
        #[async_trait::async_trait]
        impl $crate::Client for $crate::$client {
            $crate::client_common_fns!();

            async fn chat_completions_inner(
                &self,
                client: &reqwest::Client,
                data: $crate::ChatCompletionsData,
            ) -> anyhow::Result<$crate::ChatCompletionsOutput> {
                let request_data = $prepare_chat_completions(self, data)?;
                let builder = self.request_builder(client, request_data)?;
                $chat_completions(builder, self.model()).await
            }

            async fn chat_completions_streaming_inner(
                &self,
                client: &reqwest::Client,
                handler: &mut $crate::SseHandler,
                data: $crate::ChatCompletionsData,
            ) -> Result<()> {
                let request_data = $prepare_chat_completions(self, data)?;
                let builder = self.request_builder(client, request_data)?;
                $chat_completions_streaming(builder, handler, self.model()).await
            }

            async fn embeddings_inner(
                &self,
                client: &reqwest::Client,
                data: &$crate::EmbeddingsData,
            ) -> Result<$crate::EmbeddingsOutput> {
                let request_data = $prepare_embeddings(self, data)?;
                let builder = self.request_builder(client, request_data)?;
                $embeddings(builder, self.model()).await
            }

            async fn rerank_inner(
                &self,
                client: &reqwest::Client,
                data: &$crate::RerankData,
            ) -> Result<$crate::RerankOutput> {
                let request_data = $prepare_rerank(self, data)?;
                let builder = self.request_builder(client, request_data)?;
                $rerank(builder, self.model()).await
            }
        }
    };
}

#[macro_export]
macro_rules! config_get_fn {
    ($field_name:ident, $fn_name:ident) => {
        fn $fn_name(&self) -> anyhow::Result<String> {
            let full_name = Self::name(&self.config);
            // Strip package namespace prefix (e.g. "pantheon/claude" → "claude")
            // so package clients look for the same env vars as root clients,
            // e.g. CLAUDE_API_KEY rather than the invalid PANTHEON/CLAUDE_API_KEY.
            let env_prefix = full_name
                .rsplit_once('/')
                .map_or(full_name, |(_, bare)| bare);
            let env_name =
                format!("{}_{}", env_prefix, stringify!($field_name)).to_ascii_uppercase();
            std::env::var(&env_name)
                .ok()
                .or_else(|| self.config.$field_name.clone())
                .ok_or_else(|| {
                    anyhow::Error::new(harnx_core::error::ModelFallbackReason::Unavailable)
                        .context(format!("Miss '{}'", stringify!($field_name)))
                })
        }
    };
}

#[macro_export]
macro_rules! unsupported_model {
    ($name:expr) => {
        anyhow::bail!("Unsupported model '{}'", $name)
    };
}
