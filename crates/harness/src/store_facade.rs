//! Keep public store handles independent of their storage adapters.

macro_rules! store_facade {
    (
        $(#[$doc:meta])* $name:ident($storage:ident, $sqlite:ident) -> $error:ty;
        [$(in_memory $in_memory:ident;)? $(field $field:ident: $field_type:ty;)*]
        $(@storage [$(fn $raw:ident(&self $(, $input:ident: $input_type:ty)* $(,)?) -> $output:ty;)*])?
        $(
            $(#[$attribute:meta])*
            $visibility:vis fn $method:ident(&self $(, $arg:ident: $arg_type:ty)* $(,)?)
                -> $result:ty;
        )*
    ) => {
        $(#[$doc])*
        #[derive(Debug)]
        pub struct $name {
            storage: Box<dyn $storage>,
            $($field: $field_type,)*
        }

        impl $name {
            pub fn open(path: &std::path::Path) -> Result<Self, $error> {
                $sqlite::open(path).map(Self::from_storage)
            }

            $(
                pub fn $in_memory() -> Result<Self, $error> {
                    $sqlite::$in_memory().map(Self::from_storage)
                }
            )?

            fn from_storage(storage: impl $storage + 'static) -> Self {
                Self {
                    storage: Box::new(storage),
                    $($field: Default::default(),)*
                }
            }

            pub(crate) fn open_selected(path: &std::path::Path, storage: &crate::storage::Storage) -> Result<Self, $error> {
                #[cfg(all(feature = "surrealdb", not(target_os = "android")))]
                if let Some(db) = &storage.surreal {
                    return Ok(Self::from_storage(SurrealStorage::new(db.clone())));
                }
                let _ = storage;
                Self::open(path)
            }

            $(
                $(#[$attribute])*
                $visibility fn $method(&self $(, $arg: $arg_type)*) -> $result {
                    self.storage.$method($($arg),*)
                }
            )*
        }

        trait $storage: std::fmt::Debug + Send + Sync {
            $($(fn $raw(&self $(, $input: $input_type)*) -> $output;)*)?
            $(
                $(#[$attribute])*
                fn $method(&self $(, $arg: $arg_type)*) -> $result;
            )*
        }

        impl $storage for $sqlite {
            $($(
                fn $raw(&self $(, $input: $input_type)*) -> $output {
                    $sqlite::$raw(self $(, $input)*)
                }
            )*)?
            $(
                $(#[$attribute])*
                fn $method(&self $(, $arg: $arg_type)*) -> $result {
                    $sqlite::$method(self $(, $arg)*)
                }
            )*
        }
    };
}

pub(crate) use store_facade;
