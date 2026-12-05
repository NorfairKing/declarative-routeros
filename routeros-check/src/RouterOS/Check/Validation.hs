{-# LANGUAGE OverloadedStrings #-}

-- | Every problem at once, because the file being checked resets a router.
-- Deliberately not a 'Monad': @>>=@ would stop at the first failure.
module RouterOS.Check.Validation
  ( Validation (..),
    validationFailure,
    ToReport (..),
    renderProblems,
    dieWithProblems,
  )
where

import Data.List.NonEmpty (NonEmpty (..))
import qualified Data.List.NonEmpty as NE
import Data.Text (Text)
import qualified Data.Text as T
import qualified Data.Text.IO as TIO
import Error.Diagnose
import Path
import Prettyprinter (defaultLayoutOptions, layoutSmart)
import Prettyprinter.Render.Terminal (renderStrict)
import System.Exit (exitFailure)
import System.IO (Handle, hSetEncoding, utf8)

data Validation e a
  = ValidationFailure !(NonEmpty e)
  | ValidationSuccess !a

instance Functor (Validation e) where
  fmap _ (ValidationFailure es) = ValidationFailure es
  fmap f (ValidationSuccess a) = ValidationSuccess (f a)

instance Applicative (Validation e) where
  pure = ValidationSuccess
  ValidationFailure es1 <*> ValidationFailure es2 = ValidationFailure (es1 <> es2)
  ValidationFailure es1 <*> ValidationSuccess _ = ValidationFailure es1
  ValidationSuccess _ <*> ValidationFailure es2 = ValidationFailure es2
  ValidationSuccess f <*> ValidationSuccess a = ValidationSuccess (f a)

validationFailure :: e -> Validation e a
validationFailure e = ValidationFailure (e :| [])

class ToReport e where
  toReport :: e -> Report String

-- | Coloured unconditionally, so what the goldens compare is what a reader
-- sees.
renderProblems :: (ToReport e) => SomeBase File -> String -> NonEmpty e -> Text
renderProblems path contents problems =
  let diagnostic =
        foldl
          addReport
          -- diagnose wants a String for the name it quotes lines under.
          (addFile mempty (fromSomeFile path) contents)
          (map toReport (NE.toList problems))
      rendered =
        renderStrict
          ( layoutSmart
              defaultLayoutOptions
              (defaultStyle <$> prettyDiagnostic WithUnicode (TabSize 2) diagnostic)
          )
      counted = case NE.length problems of
        1 -> "1 problem. Do not apply this file."
        n -> T.pack (unwords [show n, "problems. Do not apply this file."])
   in T.concat [rendered, counted, "\n"]

dieWithProblems :: (ToReport e) => Handle -> SomeBase File -> String -> NonEmpty e -> IO a
dieWithProblems handle path contents problems = do
  -- The box drawing is not ASCII and a build sandbox has no locale.
  hSetEncoding handle utf8
  TIO.hPutStr handle (renderProblems path contents problems)
  exitFailure
