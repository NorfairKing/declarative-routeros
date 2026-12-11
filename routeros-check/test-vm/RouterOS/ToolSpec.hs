{-# LANGUAGE LambdaCase #-}
{-# LANGUAGE OverloadedStrings #-}
{-# LANGUAGE QuasiQuotes #-}

-- | The one path in this repository that a vm importing over its own console
-- never touches. RouterOS prints nothing about an import run over ssh, though
-- the same command on a console prints every line it applied, and it accepts a
-- connection well before it will authenticate one.
module RouterOS.ToolSpec (spec) where

import Control.Concurrent (threadDelay)
import Control.Exception.Safe (bracket, catchAny, displayException, finally, throwIO, tryAny)
import Control.Monad (when)
import Data.Aeson (encodeFile, object, (.=))
import Data.Foldable (for_)
import Data.List (isInfixOf)
import Data.Maybe (fromMaybe)
import qualified Data.Text as T
import qualified Data.Text.IO as TIO
import Network.Socket
import Path
import Path.IO
import RouterOS.Check.File (readFileAsUtf8, writeFileAsUtf8)
import RouterOS.Postflight (Entry (..), entriesIn, leftOver, missing, outOfOrder, unasked)
import System.Environment (getEnvironment, lookupEnv)
import System.Exit
import System.IO
import System.Process
import System.Timeout (timeout)
import Test.Syd
import Text.Read (readMaybe)

spec :: Spec
spec = do
  -- Bounded, though the tool itself waits for a router indefinitely on
  -- purpose: a router that is never coming back is a test that never finishes,
  -- and one that hangs takes the build's lock with it for as long as nobody
  -- notices.
  let tool :: [String] -> IO (ExitCode, String)
      tool arguments = do
        environment <- getEnvironment
        let started =
              (proc "declarative-routeros" arguments)
                { env = Just (environment <> [("ROUTEROS_SSH_PASSWORD", "vmtest-password")])
                }
        finished <- timeout (20 * 60 * 1000 * 1000) (readCreateProcessWithExitCode started "")
        case finished of
          Nothing ->
            pure
              ( ExitFailure 1,
                unwords ("it never finished:" : "declarative-routeros" : arguments)
              )
          Just (code, out, err) -> pure (code, out <> err)
  -- Every subcommand but @router@ is told which router on the command line,
  -- and the address is the first positional, so this goes before any file.
  let reach :: Router -> [String]
      reach router = ["--username", "admin", "--port", show (routerPort router), "127.0.0.1"]
  let shouldSucceed :: String -> (ExitCode, String) -> IO ()
      shouldSucceed what (code, output) = case code of
        ExitSuccess -> pure ()
        ExitFailure status ->
          expectationFailure (unlines [unwords [what, "failed with exit code", concat [show status, ":"]], output])
  let checkedHalvesOf :: Path Rel Dir -> IO (Path Abs Dir)
      checkedHalvesOf name = do
        dir <- resolveDir' . fromMaybe "../checked" =<< lookupEnv "ROUTEROS_CHECKED"
        pure (dir </> name)
  -- Seconds the router waits to be confirmed before it rolls back, or nothing
  -- to deploy without that.
  let settingsWith :: Maybe Integer -> Router -> Path Abs Dir -> Path Abs File -> Path Abs File -> Path Abs Dir -> IO (Path Abs File)
      settingsWith confirmWithin router record prefix rest recordInto = do
        let file = record </> [relfile|router.json|]
        -- Hands over what it is given, so a test can look it up itself.
        let postflight = record </> [relfile|postflight|]
        writeFileAsUtf8 postflight $
          T.unlines
            [ "#!/bin/sh",
              T.pack (unwords ["cp \"$1\"", show (fromAbsFile (record </> [relfile|looked-up-in.rsc|]))])
            ]
        permissions <- getPermissions postflight
        setPermissions postflight (setOwnerExecutable True permissions)
        encodeFile
          (fromAbsFile file)
          ( object
              [ "name" .= ("held" :: String),
                "username" .= ("admin" :: String),
                "address" .= ("127.0.0.1" :: String),
                "port" .= toInteger (routerPort router),
                "prefix" .= fromAbsFile prefix,
                "rest" .= fromAbsFile rest,
                "checkedAgainst" .= fromAbsFile (record </> [relfile|export-verbose.rsc|]),
                "recordInto" .= fromAbsDir recordInto,
                -- What the tool tells a person to run when the router has
                -- changed: printed, never run, so any command will do.
                "downloadWith" .= ("declarative-routeros download" :: String),
                "postflightWith" .= fromAbsFile postflight,
                "confirmWithin" .= confirmWithin
              ]
          )
        pure file
  -- As a deployment is built unless told otherwise.
  let settingsFor :: Router -> Path Abs Dir -> Path Abs File -> Path Abs File -> Path Abs Dir -> IO (Path Abs File)
      settingsFor = settingsWith (Just 300)
  -- What a deployment arms the router with to roll it back, which one that
  -- was confirmed must not leave behind.
  let shouldBeDisarmed :: Path Abs Dir -> IO ()
      shouldBeDisarmed record = do
        export <- readFileAsUtf8 (record </> [relfile|export.rsc|])
        when ("declarative-routeros-deadman" `T.isInfixOf` export) $
          expectationFailure (unlines ["the router is still armed to roll back:", T.unpack export])
  -- An export starts with when it was made.
  let configurationIn :: Path Abs Dir -> IO [T.Text]
      configurationIn record =
        dropWhile ("#" `T.isPrefixOf`) . T.lines <$> readFileAsUtf8 (record </> [relfile|export.rsc|])
  -- What the router answers, or Nothing while it does not.
  let askRouter :: Router -> String -> IO (Maybe T.Text)
      askRouter router command = do
        let asked =
              proc
                "sshpass"
                [ "-p",
                  "vmtest-password",
                  "ssh",
                  "-o",
                  "StrictHostKeyChecking=no",
                  "-o",
                  "UserKnownHostsFile=/dev/null",
                  "-o",
                  "ConnectTimeout=5",
                  "-p",
                  show (routerPort router),
                  "admin@127.0.0.1",
                  command
                ]
        answered <- timeout (20 * 1000 * 1000) (readCreateProcessWithExitCode asked "")
        pure $ case answered of
          Just (ExitSuccess, out, _) -> Just (T.strip (T.pack out))
          _ -> Nothing
  -- A deployment stopped right after it has told the router to reset, which
  -- leaves the rest of it to the router.
  let deployUntilTheReset :: Path Abs File -> IO ()
      deployUntilTheReset settings = do
        environment <- getEnvironment
        let deployment =
              (proc "declarative-routeros" ["router", "--settings", fromAbsFile settings, "--yes"])
                { std_out = CreatePipe,
                  env = Just (environment <> [("ROUTEROS_SSH_PASSWORD", "vmtest-password")])
                }
        bracket (createProcess deployment) cleanupProcess $ \case
          (_, Just fromDeployment, _, deploying) -> do
            let untilTheReset = do
                  line <- TIO.hGetLine fromDeployment
                  TIO.putStrLn line
                  when (not ("waiting for the router to have reset" `T.isInfixOf` line)) untilTheReset
            reset <- timeout (20 * 60 * 1000 * 1000) untilTheReset
            when (reset /= Just ()) $
              expectationFailure "the deployment never said it had told the router to reset"
            terminateProcess deploying
            _ <- waitForProcess deploying
            pure ()
          _ -> expectationFailure "the deployment started without the pipe it was asked for"
  let freePort :: IO PortNumber
      freePort = bracket (socket AF_INET Stream defaultProtocol) close $ \sock -> do
        bind sock (SockAddrInet 0 (tupleToHostAddress (127, 0, 0, 1)))
        socketPort sock
  let waitUntilReady :: Handle -> IO ()
      waitUntilReady fromRouter = do
        line <- TIO.hGetLine fromRouter
        TIO.putStrLn line
        if "ready for ssh" `T.isInfixOf` line then pure () else waitUntilReady fromRouter
  let readiness :: PortNumber -> Started -> IO Router
      readiness port = \case
        (Just toRouter, Just fromRouter, _, _) -> do
          -- Long, because this is a router booting under emulation.
          ready <- timeout (20 * 60 * 1000 * 1000) (waitUntilReady fromRouter)
          case ready of
            Just () -> pure (Router port toRouter)
            Nothing -> fail "the router never said it was ready for ssh"
        _ -> fail "the router started without the pipes it was asked for"
  let boot :: Int -> IO (Router, Started)
      boot triesLeft = do
        port <- freePort
        environment <- getEnvironment
        command <- resolveFile' . fromMaybe "../vmrouter" =<< lookupEnv "ROUTEROS_VMROUTER"
        let asked =
              (proc (fromAbsFile command) [])
                { std_in = CreatePipe,
                  std_out = CreatePipe,
                  env =
                    Just $
                      environment
                        <> [("VMTEST_SSHPORT", show port), ("VMTEST_HOLD", "1")]
                }
        started <- createProcess asked
        came <- tryAny (readiness port started)
        case came of
          Right router -> pure (router, started)
          Left complaint -> do
            cleanupProcess started
            if triesLeft > 1
              then do
                TIO.putStrLn
                  (T.pack (unwords ["no router on port", concat [show port, ":"], displayException complaint]))
                boot (triesLeft - 1)
              else throwIO complaint
  -- Stopping an already-gone process would replace whatever a test was
  -- failing about with a broken pipe.
  let shutDown :: Router -> Started -> IO ()
      shutDown router started = do
        let told :: IO ()
            told = do
              hPutStrLn (routerStop router) "stop"
              hFlush (routerStop router)
        told `catchAny` (\_ -> pure ()) `finally` cleanupProcess started
  let withRouter :: (Router -> IO ()) -> IO ()
      withRouter act = do
        -- A port is chosen by binding one and letting go of it, so between
        -- that and qemu taking it something else can.
        -- Indistinguishable from a router that would not boot, and both are
        -- answered by trying again somewhere else.
        (router, started) <- boot 3
        act router `finally` shutDown router started

  withoutTimeout $
    describe "over ssh, against a router that is up" $
      around withRouter $ do
        it "imports a file, and says that it did" $ \router -> do
          examples <- resolveDir' . fromMaybe "../examples" =<< lookupEnv "ROUTEROS_CHECK_EXAMPLES"
          let configuration = examples </> [relfile|valid/minimal.rsc|]
          shouldSucceed "the import"
            =<< tool (["import"] <> reach router <> [fromAbsFile configuration])

        it "refuses, before importing, a command written on the line of its menu that the router cannot compile" $ \router -> do
          withSystemTempDir "routeros-import" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            let configuration = record </> [relfile|one-line.rsc|]
            writeFileAsUtf8 configuration $
              T.unlines
                [ "/ip firewall filter add action=accept chain=input comment=before",
                  "/ip firewall filter add action=accept chain=input no-such-parameter=yes"
                ]
            exportBefore <- readFileAsUtf8 (record </> [relfile|export.rsc|])
            (code, output) <- tool (["import"] <> reach router <> [fromAbsFile configuration])
            case code of
              ExitSuccess ->
                expectationFailure (unlines ["it imported a line the router cannot compile:", output])
              ExitFailure _ ->
                when (not ("no-such-parameter" `isInfixOf` output)) $
                  expectationFailure
                    (unlines ["it stopped, but without naming what the router does not know:", output])
            withSystemTempDir "routeros-after" $ \recordAfter -> do
              shouldSucceed "reading the router afterwards"
                =<< tool (["download"] <> reach router <> ["--into", fromAbsDir recordAfter])
              exportAfter <- readFileAsUtf8 (recordAfter </> [relfile|export.rsc|])
              -- RouterOS adds objects of its own for a while after it boots, so
              -- what the router had before has to still be there, rather than
              -- be all there is.
              let removed = filter (`notElem` T.lines exportAfter) (T.lines exportBefore)
              when (not (null removed)) $
                expectationFailure (unlines ("it changed the router anyway, which no longer has:" : map T.unpack removed))
              when ("comment=before" `T.isInfixOf` exportAfter) $
                expectationFailure (unlines ["it imported the line before the one the router cannot compile:", T.unpack exportAfter])

        -- The router is asked before anything is applied, so whatever the file
        -- creates is not there yet when the lines using it are asked about.
        it "imports a file that uses what it creates" $ \router -> do
          withSystemTempDir "routeros-import" $ \dir -> do
            let configuration = dir </> [relfile|creates.rsc|]
            writeFileAsUtf8 configuration $
              T.unlines
                [ "/interface bridge",
                  "add name=created",
                  "/ip address",
                  "add address=10.9.9.1/24 interface=created"
                ]
            shouldSucceed "the import"
              =<< tool (["import"] <> reach router <> [fromAbsFile configuration])

        it "resets into one half, waits, and imports the other onto what came up" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          shouldSucceed "the reset"
            =<< tool
              (["reset-into"] <> reach router <> [fromAbsFile (halves </> [relfile|prefix.rsc|])])
          shouldSucceed "waiting for the router" =<< tool (["wait"] <> reach router)
          shouldSucceed "the second stage"
            =<< tool
              (["import"] <> reach router <> [fromAbsFile (halves </> [relfile|rest.rsc|])])

        -- The one command that ever runs against a router anybody owns.
        it "applies both halves and records what the router became" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            -- For this router, whatever it says about itself right now.
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            settings <-
              settingsFor
                router
                record
                (halves </> [relfile|prefix.rsc|])
                (halves </> [relfile|rest.rsc|])
                record
            shouldSucceed "applying both halves"
              =<< tool ["router", "--settings", fromAbsFile settings, "--yes"]
            exportVerbose <- readFileAsUtf8 (record </> [relfile|export-verbose.rsc|])
            lookedUpIn <- readFileAsUtf8 (record </> [relfile|looked-up-in.rsc|])
            when (lookedUpIn /= exportVerbose) $
              expectationFailure "the post-flight was not given what the deployment recorded"
            -- A record missing one is a check that does not run the next time.
            for_
              [ [relfile|export.rsc|],
                [relfile|export-verbose.rsc|],
                [relfile|chassis.json|]
              ]
              $ \name -> do
                written <- doesFileExist (record </> name)
                when (not written) $
                  expectationFailure (unwords [fromRelFile name, "was not recorded"])
            shouldBeDisarmed record

        -- A router drops the connection that told it to reset, sometimes before
        -- that connection has said anything, and whatever deployed it can go
        -- away at any point after.
        -- Neither may leave the router with the half that gets you back in and
        -- without the other.
        it "finishes a deployment on the router itself when whatever deployed it goes away right after the reset" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            let prefix = halves </> [relfile|prefix.rsc|]
            let rest = halves </> [relfile|rest.rsc|]
            -- Armed, nothing would be left to confirm it, and it would roll
            -- back underneath this test.
            settings <- settingsWith Nothing router record prefix rest record
            deployUntilTheReset settings
            shouldSucceed "waiting for the router" =<< tool (["wait"] <> reach router)
            asked <- concat <$> mapM (\file -> entriesIn (Abs file) <$> readFileAsUtf8 file) [prefix, rest]
            -- The router may still be importing when it first answers.
            let lookUp :: Int -> IO [Entry]
                lookUp triesLeft = withSystemTempDir "routeros-after" $ \recordAfter -> do
                  shouldSucceed "reading the router afterwards"
                    =<< tool (["download"] <> reach router <> ["--into", fromAbsDir recordAfter])
                  let exportVerbose = recordAfter </> [relfile|export-verbose.rsc|]
                  has <- entriesIn (Abs exportVerbose) <$> readFileAsUtf8 exportVerbose
                  case missing asked has of
                    [] -> pure []
                    stillMissing
                      | triesLeft <= 1 -> pure stillMissing
                      | otherwise -> do
                          threadDelay (10 * 1000 * 1000)
                          lookUp (triesLeft - 1)
            lookUp 60 `shouldReturn` []

        it "redeploys, when forced, a router a deployment left half way" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            let prefix = halves </> [relfile|prefix.rsc|]
            settings <-
              settingsFor
                router
                record
                prefix
                (halves </> [relfile|rest.rsc|])
                record
            shouldSucceed "leaving the router half way"
              =<< tool (["reset-into"] <> reach router <> [fromAbsFile prefix])
            shouldSucceed "waiting for the router" =<< tool (["wait"] <> reach router)
            (code, output) <-
              tool ["router", "--settings", fromAbsFile settings, "--yes"]
            case code of
              ExitSuccess ->
                expectationFailure (unlines ["it deployed against a router it had not read:", output])
              ExitFailure _ ->
                when (not ("--force" `isInfixOf` output)) $
                  expectationFailure
                    (unlines ["it stopped without saying how to redeploy anyway:", output])
            shouldSucceed "redeploying, forced"
              =<< tool ["router", "--settings", fromAbsFile settings, "--yes", "--force"]
            exportVerbose <- readFileAsUtf8 (record </> [relfile|export-verbose.rsc|])
            lookedUpIn <- readFileAsUtf8 (record </> [relfile|looked-up-in.rsc|])
            when (lookedUpIn /= exportVerbose) $
              expectationFailure "the forced deployment did not record what it looked up"

        -- Nothing a check can see: the file is fine, it just leaves no way in.
        it "rolls back an import of the second half that locks out whatever imported it" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            let rest = record </> [relfile|locks-out.rsc|]
            writeFileAsUtf8 rest $
              T.unlines
                [ "/ip firewall filter",
                  "add action=drop chain=input comment=locks-out dst-port=22 protocol=tcp"
                ]
            settings <-
              settingsWith
                (Just 60)
                router
                record
                (halves </> [relfile|prefix.rsc|])
                rest
                record
            (code, output) <-
              tool ["router", "--settings", fromAbsFile settings, "import-rest"]
            case code of
              ExitSuccess ->
                expectationFailure (unlines ["it called a router it cannot reach imported:", output])
              ExitFailure _ ->
                when (not ("configuration it had before this deployment" `isInfixOf` output)) $
                  expectationFailure (unlines ["it stopped without saying the router rolls back:", output])
            shouldSucceed "waiting for the router" =<< tool (["wait"] <> reach router)
            withSystemTempDir "routeros-after" $ \recordAfterRollback -> do
              shouldSucceed "reading the router afterwards"
                =<< tool (["download"] <> reach router <> ["--into", fromAbsDir recordAfterRollback])
              configurationBefore <- configurationIn record
              configurationIn recordAfterRollback `shouldReturn` configurationBefore

        it "imports the second half and disarms what would roll it back" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            let rest = record </> [relfile|kept.rsc|]
            writeFileAsUtf8 rest $
              T.unlines
                [ "/ip firewall filter",
                  "add action=accept chain=input comment=kept"
                ]
            settings <-
              settingsWith
                (Just 60)
                router
                record
                (halves </> [relfile|prefix.rsc|])
                rest
                record
            shouldSucceed "importing the second half"
              =<< tool ["router", "--settings", fromAbsFile settings, "import-rest"]
            -- Well past the window, so a router that was left armed has rolled
            -- back by now, and lost what was imported.
            threadDelay (180 * 1000 * 1000)
            shouldSucceed "waiting for the router" =<< tool (["wait"] <> reach router)
            shouldSucceed "reading the router afterwards"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            export <- readFileAsUtf8 (record </> [relfile|export.rsc|])
            when (not ("comment=kept" `T.isInfixOf` export)) $
              expectationFailure (unlines ["it rolled back an import it had confirmed:", T.unpack export])
            shouldBeDisarmed record

        -- A script stops at the first command that fails, so a router armed
        -- only after the second half would never be armed by one that fails.
        it "rolls back a deployment whose second half locks it out and then fails" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            let rest = record </> [relfile|fails.rsc|]
            writeFileAsUtf8 rest $
              T.unlines
                [ "/ip firewall filter",
                  "add action=drop chain=input comment=locks-out dst-port=22 protocol=tcp",
                  ":error \"half way\""
                ]
            settings <-
              settingsWith
                (Just 60)
                router
                record
                (halves </> [relfile|prefix.rsc|])
                rest
                record
            -- What it does after the reset is wait for a second half that never
            -- finishes, and only the router decides whether it rolls back.
            deployUntilTheReset settings
            shouldSucceed "waiting for the router" =<< tool (["wait"] <> reach router)
            withSystemTempDir "routeros-after" $ \recordAfterRollback -> do
              shouldSucceed "reading the router afterwards"
                =<< tool (["download"] <> reach router <> ["--into", fromAbsDir recordAfterRollback])
              configurationBefore <- configurationIn record
              configurationIn recordAfterRollback `shouldReturn` configurationBefore

        -- A deployment can stop for any reason at all once the router has
        -- reset, and the configuration may be fine: it rolls back all the
        -- same, but not before the window is over.
        it "rolls back a deployment that stops after the reset, once its window is over" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            let rest = record </> [relfile|interrupted.rsc|]
            writeFileAsUtf8 rest $
              T.unlines
                [ "/ip firewall filter",
                  "add action=accept chain=input comment=interrupted"
                ]
            settings <-
              settingsWith
                (Just 90)
                router
                record
                (halves </> [relfile|prefix.rsc|])
                rest
                record
            deployUntilTheReset settings
            -- The router's own uptime, because the countdown counts that.
            let restAndUptime :: IO (Maybe (Bool, Int))
                restAndUptime = do
                  answer <- askRouter router ":put ([:len [/ip firewall filter find comment=interrupted]] . \",\" . [/system resource get uptime])"
                  pure $ case T.splitOn "," <$> answer of
                    Just [rules, uptime] -> do
                      count <- readMaybe (T.unpack rules) :: Maybe Int
                      seconds <- mapM (readMaybe . T.unpack) (T.splitOn ":" uptime)
                      case seconds of
                        [hours, minutes, secs] -> Just (count > 0, hours * 3600 + minutes * 60 + secs)
                        _ -> Nothing
                    _ -> Nothing
            -- The longest the router was up with the rest, once the rest is
            -- gone again.
            let untilRolledBack :: Maybe Int -> Int -> IO Int
                untilRolledBack longest attemptsLeft
                  | attemptsLeft <= 0 =
                      expectationFailure (unwords ["it did not roll back; it was last seen with the rest at", maybe "no" show longest, "seconds of uptime"])
                  | otherwise = do
                      looked <- restAndUptime
                      let next :: Maybe Int -> IO Int
                          next seen = do
                            threadDelay (1000 * 1000)
                            untilRolledBack seen (attemptsLeft - 1)
                      case (looked, longest) of
                        (Just (True, uptime), _) -> next (Just uptime)
                        (Just (False, _), Just seconds) -> pure seconds
                        _ -> next longest
            longest <- untilRolledBack Nothing 900
            -- The countdown starts once the router is up, so it ends no sooner
            -- than the whole window into its uptime, give or take one look.
            when (longest < 80) $
              expectationFailure (unwords ["it rolled back after", show longest, "seconds of uptime"])
            withSystemTempDir "routeros-after" $ \recordAfterRollback -> do
              shouldSucceed "reading the router afterwards"
                =<< tool (["download"] <> reach router <> ["--into", fromAbsDir recordAfterRollback])
              configurationBefore <- configurationIn record
              configurationIn recordAfterRollback `shouldReturn` configurationBefore

        -- Any way of ending up without a command the file gave will do, and a file
        -- that takes its own rule away again is one the router accepts every
        -- line of.
        it "fails a deployment the post-flight finds commands missing from, and the post-flight names them" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            let rest = record </> [relfile|taken-away.rsc|]
            writeFileAsUtf8 rest $
              T.unlines
                [ "/ip firewall filter",
                  "add action=accept chain=input comment=taken-away-again",
                  "remove [ find comment=taken-away-again ]"
                ]
            settings <-
              settingsFor
                router
                record
                (halves </> [relfile|prefix.rsc|])
                rest
                record
            recordBefore <- mapM (readFileAsUtf8 . (record </>)) [[relfile|export.rsc|], [relfile|export-verbose.rsc|], [relfile|chassis.json|]]
            let lookedUpIn = record </> [relfile|looked-up-in.rsc|]
            writeFileAsUtf8 (record </> [relfile|postflight|]) $
              T.unlines
                [ "#!/bin/sh",
                  T.pack (unwords ["cp \"$1\"", show (fromAbsFile lookedUpIn)]),
                  "exit 1"
                ]
            (code, output) <-
              tool ["router", "--settings", fromAbsFile settings, "--yes"]
            case code of
              ExitSuccess ->
                expectationFailure
                  (unlines ["it called a router done though its post-flight failed:", output])
              ExitFailure _ ->
                when (not ("--force" `isInfixOf` output)) $
                  expectationFailure
                    (unlines ["it stopped without saying how to redeploy:", output])
            -- The checks read the record, and a record of a router that is not
            -- what its configuration says is one they refuse that configuration
            -- over, which is the one the next deployment needs.
            recordAfter <- mapM (readFileAsUtf8 . (record </>)) [[relfile|export.rsc|], [relfile|export-verbose.rsc|], [relfile|chassis.json|]]
            when (recordAfter /= recordBefore) $
              expectationFailure "it recorded a router its post-flight failed"
            let prefix = halves </> [relfile|prefix.rsc|]
            asked <- concat <$> mapM (\file -> entriesIn (Abs file) <$> readFileAsUtf8 file) [prefix, rest]
            has <- entriesIn (Abs lookedUpIn) <$> readFileAsUtf8 lookedUpIn
            missing asked has
              `shouldBe` [ Entry
                             { entryFile = Abs rest,
                               entryLine = 2,
                               entrySection = "ip firewall filter",
                               entryVerb = "add",
                               entrySelects = Just [],
                               entryArgs = [("action", "accept"), ("chain", "input"), ("comment", "taken-away-again")],
                               entryText = "add action=accept chain=input comment=taken-away-again"
                             }
                         ]
            -- What RouterOS adds of its own after a reset is not in the firewall,
            -- and a remove of what is not there leaves nothing over.
            (outOfOrder asked has, unasked asked has, leftOver asked has) `shouldBe` ([], [], [])

        -- The router it is checked against has to be the router, or the staleness
        -- gate fires first and this passes for a reason it is not testing.
        it "refuses a half that is not there, rather than deploying the other one" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            settings <-
              settingsFor
                router
                record
                (halves </> [relfile|prefix.rsc|])
                (record </> [relfile|there-is-no-such-half.rsc|])
                record
            (code, output) <-
              tool ["router", "--settings", fromAbsFile settings, "--yes"]
            case code of
              ExitSuccess ->
                expectationFailure
                  (unlines ["it deployed anyway, with half the configuration missing:", output])
              ExitFailure _ ->
                when (not ("there-is-no-such-half.rsc" `isInfixOf` output)) $
                  expectationFailure
                    (unlines ["it stopped, but not over the missing half:", output])

        -- The checks pass a word the router has never used when it is marked
        -- untried, and the vm may run another RouterOS than the router, so the
        -- router is the only one left to ask.
        it "refuses, before resetting, a half the router cannot compile" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            shouldSucceed "reading the router first"
              =<< tool (["download"] <> reach router <> ["--into", fromAbsDir record])
            let rest = record </> [relfile|unknown-parameter.rsc|]
            writeFileAsUtf8 rest $
              T.unlines
                [ "/ip firewall filter",
                  "add action=accept chain=input no-such-parameter=yes"
                ]
            settings <-
              settingsFor
                router
                record
                (halves </> [relfile|prefix.rsc|])
                rest
                record
            exportBefore <- readFileAsUtf8 (record </> [relfile|export.rsc|])
            (code, output) <-
              tool ["router", "--settings", fromAbsFile settings, "--yes"]
            case code of
              ExitSuccess ->
                expectationFailure (unlines ["it deployed a half the router cannot compile:", output])
              ExitFailure _ ->
                when (not ("no-such-parameter" `isInfixOf` output)) $
                  expectationFailure
                    (unlines ["it stopped, but without naming what the router does not know:", output])
            withSystemTempDir "routeros-after" $ \recordAfter -> do
              shouldSucceed "reading the router afterwards"
                =<< tool (["download"] <> reach router <> ["--into", fromAbsDir recordAfter])
              exportAfter <- readFileAsUtf8 (recordAfter </> [relfile|export.rsc|])
              -- RouterOS adds objects of its own for a while after it boots, so
              -- what the router had before has to still be there, rather than
              -- be all there is.
              let removed = filter (`notElem` T.lines exportAfter) (T.lines exportBefore)
              when (not (null removed)) $
                expectationFailure (unlines ("it changed the router anyway, which no longer has:" : map T.unpack removed))

        it "refuses a router that is not the one the checks read" $ \router -> do
          halves <- checkedHalvesOf [reldir|reachable|]
          withSystemTempDir "routeros-applied" $ \record -> do
            -- No export in the record, so what it was checked against is not this
            -- router.
            settings <-
              settingsFor
                router
                record
                (halves </> [relfile|prefix.rsc|])
                (halves </> [relfile|rest.rsc|])
                record
            writeFileAsUtf8 (record </> [relfile|export-verbose.rsc|]) "not this router"
            (code, output) <-
              tool ["router", "--settings", fromAbsFile settings, "--yes"]
            case code of
              ExitSuccess ->
                expectationFailure (unlines ["it deployed against a router it had not read:", output])
              ExitFailure _ -> do
                when (not ("download" `isInfixOf` output)) $
                  expectationFailure
                    (unlines ["it stopped without saying how to fix it:", output])
                recorded <- doesFileExist (record </> [relfile|export.rsc|])
                when recorded $
                  expectationFailure "it recorded a deployment it refused to do"

data Router = Router
  { -- | What the router's ssh is forwarded to, since a vm on a user-mode
    -- network is reachable no other way.
    routerPort :: !PortNumber,
    -- | Anything written here brings it down.
    routerStop :: !Handle
  }

type Started = (Maybe Handle, Maybe Handle, Maybe Handle, ProcessHandle)
