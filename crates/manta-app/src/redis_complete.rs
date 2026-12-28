//! Redis commands: their arguments, completion and highlighting (GPUI-free).

use std::collections::BTreeSet;
use std::ops::Range;

use manta_core::classifier::redis::{CliArg, scan_cli_args};
use manta_core::keyvalue::KvBytes;

use crate::sql_complete::{SqlSuggestion, SuggestionKind};
use crate::sql_spans::{is_redis_note, redis_lines};

const MAX_SUGGESTIONS: usize = 50;

pub struct RedisCommand {
    /// With the subcommand, as in `CONFIG GET`.
    pub name: &'static str,
    /// The syntax as in the Redis documentation: `[…]` is optional, `<… | …>` is a choice, `...`
    /// repeats its brackets. Words in upper case are typed as they are. `KEY_NAMES`, `numkeys` and
    /// `STREAMS` tell which arguments are keys.
    pub args: &'static str,
    pub summary: &'static str,
    /// The words of `args` that are offered.
    pub options: &'static [&'static str],
}

const fn cmd(
    name: &'static str,
    args: &'static str,
    summary: &'static str,
    options: &'static [&'static str],
) -> RedisCommand {
    RedisCommand {
        name,
        args,
        summary,
        options,
    }
}

/// What `args` calls a key.
const KEY_NAMES: &[&str] = &[
    "key",
    "key1",
    "key2",
    "newkey",
    "source",
    "sourcekey",
    "src",
    "destination",
    "destkey",
    "dst",
];

/// Every command that the classifier knows and the app runs, sorted by name. The arguments are
/// those of `COMMAND DOCS` in Redis 8.
#[rustfmt::skip]
pub const REDIS_COMMANDS: &[RedisCommand] = &[
    cmd("ACL CAT", "[category]", "Lists the command categories, or the commands of one category.", &[]),
    cmd("ACL DELUSER", "username [username ...]", "Deletes users and closes their connections.", &[]),
    cmd("ACL GETUSER", "username", "Shows the rules of one user.", &[]),
    cmd("ACL LIST", "", "Shows the rules of all users.", &[]),
    cmd("ACL LOAD", "", "Reads the users again from the ACL file.", &[]),
    cmd("ACL LOG", "[count | RESET]", "Shows recently refused logins and commands. RESET clears the list.", &["RESET"]),
    cmd("ACL SAVE", "", "Writes the current users to the ACL file.", &[]),
    cmd("ACL SETUSER", "username [rule [rule ...]]", "Creates a user, or changes the rules of a user.", &[]),
    cmd("ACL USERS", "", "Lists the names of all users.", &[]),
    cmd("ACL WHOAMI", "", "Shows the user of this connection.", &[]),
    cmd("APPEND", "key value", "Adds text to the end of a string.", &[]),
    cmd("BGREWRITEAOF", "", "Rewrites the append-only file in the background.", &[]),
    cmd("BGSAVE", "[SCHEDULE]", "Saves the data to disk in the background.", &["SCHEDULE"]),
    cmd("BITCOUNT", "key [start end [BYTE | BIT]]", "Counts the bits that are 1.", &["BYTE", "BIT"]),
    cmd("BITFIELD", "key [GET encoding offset | [OVERFLOW <WRAP | SAT | FAIL>] <SET encoding offset value | INCRBY encoding offset increment> ...]", "Reads and changes integers inside a string.", &["GET", "OVERFLOW", "WRAP", "SAT", "FAIL", "SET", "INCRBY"]),
    cmd("BITFIELD_RO", "key [GET encoding offset [GET encoding offset ...]]", "Reads integers inside a string.", &["GET"]),
    cmd("BITOP", "<AND | OR | XOR | NOT | DIFF | DIFF1 | ANDOR | ONE> destkey key [key ...]", "Combines strings bit by bit and stores the result.", &["AND", "OR", "XOR", "NOT", "DIFF", "DIFF1", "ANDOR", "ONE"]),
    cmd("BITPOS", "key bit [start [end [BYTE | BIT]]]", "Finds the first bit that is 0 or 1.", &["BYTE", "BIT"]),
    cmd("CLIENT GETNAME", "", "Shows the name of this connection.", &[]),
    cmd("CLIENT ID", "", "Shows the ID of this connection.", &[]),
    cmd("CLIENT INFO", "", "Shows details of this connection.", &[]),
    cmd("CLIENT KILL", "<ip:port | [ID client-id | TYPE <NORMAL | MASTER | SLAVE | REPLICA | PUBSUB> | USER username | ADDR ip:port | LADDR ip:port | SKIPME <YES | NO> | MAXAGE maxage ...]>", "Closes connections of other clients.", &["ID", "TYPE", "NORMAL", "MASTER", "SLAVE", "REPLICA", "PUBSUB", "USER", "ADDR", "LADDR", "SKIPME", "YES", "NO", "MAXAGE"]),
    cmd("CLIENT LIST", "[TYPE <NORMAL | MASTER | REPLICA | PUBSUB>] [ID client-id [client-id ...]]", "Lists the open connections.", &["TYPE", "NORMAL", "MASTER", "REPLICA", "PUBSUB", "ID"]),
    cmd("CLUSTER ADDSLOTS", "slot [slot ...]", "Gives hash slots to this node.", &[]),
    cmd("CLUSTER ADDSLOTSRANGE", "start-slot end-slot [start-slot end-slot ...]", "Gives ranges of hash slots to this node.", &[]),
    cmd("CLUSTER BUMPEPOCH", "", "Raises the configuration epoch of the cluster.", &[]),
    cmd("CLUSTER COUNT-FAILURE-REPORTS", "node-id", "Counts the reports that a node has failed.", &[]),
    cmd("CLUSTER COUNTKEYSINSLOT", "slot", "Counts the keys in a hash slot.", &[]),
    cmd("CLUSTER DELSLOTS", "slot [slot ...]", "Takes hash slots away from this node.", &[]),
    cmd("CLUSTER DELSLOTSRANGE", "start-slot end-slot [start-slot end-slot ...]", "Takes ranges of hash slots away from this node.", &[]),
    cmd("CLUSTER FAILOVER", "[FORCE | TAKEOVER]", "Makes this replica take over from its master.", &["FORCE", "TAKEOVER"]),
    cmd("CLUSTER FLUSHSLOTS", "", "Takes all hash slots away from this node.", &[]),
    cmd("CLUSTER FORGET", "node-id", "Removes a node from the list of known nodes.", &[]),
    cmd("CLUSTER GETKEYSINSLOT", "slot count", "Lists keys in a hash slot.", &[]),
    cmd("CLUSTER INFO", "", "Shows the state of the cluster.", &[]),
    cmd("CLUSTER KEYSLOT", "key", "Shows the hash slot of a key.", &[]),
    cmd("CLUSTER LINKS", "", "Lists the connections to other nodes.", &[]),
    cmd("CLUSTER MEET", "ip port [cluster-bus-port]", "Adds a node to the cluster.", &[]),
    cmd("CLUSTER MIGRATION", "<IMPORT start-slot end-slot [start-slot end-slot ...] | CANCEL <ID task-id | ALL> | STATUS [ID task-id | ALL]>", "Starts, stops or shows the move of hash slots to this node.", &["IMPORT", "CANCEL", "ID", "ALL", "STATUS"]),
    cmd("CLUSTER MYID", "", "Shows the ID of this node.", &[]),
    cmd("CLUSTER MYSHARDID", "", "Shows the shard ID of this node.", &[]),
    cmd("CLUSTER NODES", "", "Lists the nodes of the cluster.", &[]),
    cmd("CLUSTER REPLICAS", "node-id", "Lists the replicas of a node.", &[]),
    cmd("CLUSTER REPLICATE", "node-id", "Makes this node a replica of another node.", &[]),
    cmd("CLUSTER RESET", "[HARD | SOFT]", "Makes this node forget the cluster. A replica also loses its data.", &["HARD", "SOFT"]),
    cmd("CLUSTER SAVECONFIG", "", "Writes the cluster configuration to disk.", &[]),
    cmd("CLUSTER SET-CONFIG-EPOCH", "config-epoch", "Sets the configuration epoch of a new node.", &[]),
    cmd("CLUSTER SETSLOT", "slot <IMPORTING node-id | MIGRATING node-id | NODE node-id | STABLE>", "Changes the state or the owner of a hash slot.", &["IMPORTING", "MIGRATING", "NODE", "STABLE"]),
    cmd("CLUSTER SHARDS", "", "Lists the shards with their nodes and hash slots.", &[]),
    cmd("CLUSTER SLAVES", "node-id", "Old name of CLUSTER REPLICAS.", &[]),
    cmd("CLUSTER SLOT-STATS", "<SLOTSRANGE start-slot end-slot | ORDERBY metric [LIMIT limit] [ASC | DESC]>", "Shows how much each hash slot of this node is used.", &["SLOTSRANGE", "ORDERBY", "LIMIT", "ASC", "DESC"]),
    cmd("CLUSTER SLOTS", "", "Lists which nodes hold which hash slots.", &[]),
    cmd("COMMAND", "", "Describes all commands of the server.", &[]),
    cmd("COMMAND COUNT", "", "Counts the commands of the server.", &[]),
    cmd("COMMAND DOCS", "[command-name [command-name ...]]", "Shows the documentation of commands.", &[]),
    cmd("COMMAND GETKEYS", "command [arg [arg ...]]", "Shows which arguments of a command are keys.", &[]),
    cmd("COMMAND INFO", "[command-name [command-name ...]]", "Shows details of commands.", &[]),
    cmd("COMMAND LIST", "[FILTERBY <MODULE module-name | ACLCAT category | PATTERN pattern>]", "Lists the names of commands.", &["FILTERBY", "MODULE", "ACLCAT", "PATTERN"]),
    cmd("CONFIG GET", "parameter [parameter ...]", "Reads server settings. The name can be a pattern.", &[]),
    cmd("CONFIG RESETSTAT", "", "Sets the counters of INFO back to zero.", &[]),
    cmd("CONFIG REWRITE", "", "Writes the current settings to the configuration file.", &[]),
    cmd("CONFIG SET", "parameter value [parameter value ...]", "Changes server settings until the next restart.", &[]),
    cmd("COPY", "source destination [DB destination-db] [REPLACE]", "Copies a key to another name.", &["DB", "REPLACE"]),
    cmd("DBSIZE", "", "Counts the keys in this database.", &[]),
    cmd("DECR", "key", "Subtracts 1 from a number.", &[]),
    cmd("DECRBY", "key decrement", "Subtracts an amount from a number.", &[]),
    cmd("DEL", "key [key ...]", "Deletes keys.", &[]),
    cmd("DUMP", "key", "Reads a value in the binary form that RESTORE takes.", &[]),
    cmd("ECHO", "message", "Sends the text back.", &[]),
    cmd("EVAL", "script numkeys [key [key ...]] [arg [arg ...]]", "Runs a Lua script on the server.", &[]),
    cmd("EVALSHA", "sha1 numkeys [key [key ...]] [arg [arg ...]]", "Runs a loaded Lua script by its SHA1.", &[]),
    cmd("EXISTS", "key [key ...]", "Counts how many of the keys exist.", &[]),
    cmd("EXPIRE", "key seconds [NX | XX | GT | LT]", "Deletes a key after a number of seconds.", &["NX", "XX", "GT", "LT"]),
    cmd("EXPIREAT", "key unix-time-seconds [NX | XX | GT | LT]", "Deletes a key at a time in Unix seconds.", &["NX", "XX", "GT", "LT"]),
    cmd("EXPIRETIME", "key", "Shows when a key expires, in Unix seconds.", &[]),
    cmd("FAILOVER", "[TO host port [FORCE]] [ABORT] [TIMEOUT milliseconds]", "Hands the role of master over to a replica.", &["TO", "FORCE", "ABORT", "TIMEOUT"]),
    cmd("FCALL", "function numkeys [key [key ...]] [arg [arg ...]]", "Runs a function of a loaded library.", &[]),
    cmd("FLUSHALL", "[ASYNC | SYNC]", "Deletes every key in all databases of the server.", &["ASYNC", "SYNC"]),
    cmd("FLUSHDB", "[ASYNC | SYNC]", "Deletes every key in this database.", &["ASYNC", "SYNC"]),
    cmd("FUNCTION DELETE", "library-name", "Deletes a library with its functions.", &[]),
    cmd("FUNCTION FLUSH", "[ASYNC | SYNC]", "Deletes all libraries.", &["ASYNC", "SYNC"]),
    cmd("FUNCTION LIST", "[LIBRARYNAME library-name-pattern] [WITHCODE]", "Lists the libraries and their functions.", &["LIBRARYNAME", "WITHCODE"]),
    cmd("FUNCTION LOAD", "[REPLACE] function-code", "Loads a library from its source code.", &["REPLACE"]),
    cmd("FUNCTION RESTORE", "serialized-value [FLUSH | APPEND | REPLACE]", "Loads libraries from a dump.", &["FLUSH", "APPEND", "REPLACE"]),
    cmd("FUNCTION STATS", "", "Shows the function that runs now and the engines.", &[]),
    cmd("GEOADD", "key [NX | XX] [CH] longitude latitude member [longitude latitude member ...]", "Adds places with longitude and latitude.", &["NX", "XX", "CH"]),
    cmd("GEODIST", "key member1 member2 [M | KM | FT | MI]", "Measures the distance between two places.", &["M", "KM", "FT", "MI"]),
    cmd("GEOHASH", "key [member [member ...]]", "Shows the geohash of places.", &[]),
    cmd("GEOPOS", "key [member [member ...]]", "Shows the longitude and latitude of places.", &[]),
    cmd("GEOSEARCH", "key <FROMMEMBER member | FROMLONLAT longitude latitude> <BYRADIUS radius <M | KM | FT | MI> | BYBOX width height <M | KM | FT | MI>> [ASC | DESC] [COUNT count [ANY]] [WITHCOORD] [WITHDIST] [WITHHASH]", "Finds places inside a circle or a box.", &["FROMMEMBER", "FROMLONLAT", "BYRADIUS", "M", "KM", "FT", "MI", "BYBOX", "ASC", "DESC", "COUNT", "ANY", "WITHCOORD", "WITHDIST", "WITHHASH"]),
    cmd("GEOSEARCHSTORE", "destination source <FROMMEMBER member | FROMLONLAT longitude latitude> <BYRADIUS radius <M | KM | FT | MI> | BYBOX width height <M | KM | FT | MI>> [ASC | DESC] [COUNT count [ANY]] [STOREDIST]", "Finds places inside a circle or a box and stores them.", &["FROMMEMBER", "FROMLONLAT", "BYRADIUS", "M", "KM", "FT", "MI", "BYBOX", "ASC", "DESC", "COUNT", "ANY", "STOREDIST"]),
    cmd("GET", "key", "Reads a string.", &[]),
    cmd("GETBIT", "key offset", "Reads one bit of a string.", &[]),
    cmd("GETDEL", "key", "Reads a string and deletes its key.", &[]),
    cmd("GETEX", "key [EX seconds | PX milliseconds | EXAT unix-time-seconds | PXAT unix-time-milliseconds | PERSIST]", "Reads a string and changes when its key expires.", &["EX", "PX", "EXAT", "PXAT", "PERSIST"]),
    cmd("GETRANGE", "key start end", "Reads a part of a string.", &[]),
    cmd("GETSET", "key value", "Sets a string and returns the old value.", &[]),
    cmd("HDEL", "key field [field ...]", "Deletes fields of a hash.", &[]),
    cmd("HEXISTS", "key field", "Checks if a hash has a field.", &[]),
    cmd("HEXPIRE", "key seconds [NX | XX | GT | LT] FIELDS numfields field [field ...]", "Deletes fields of a hash after a number of seconds.", &["NX", "XX", "GT", "LT", "FIELDS"]),
    cmd("HEXPIREAT", "key unix-time-seconds [NX | XX | GT | LT] FIELDS numfields field [field ...]", "Deletes fields of a hash at a time in Unix seconds.", &["NX", "XX", "GT", "LT", "FIELDS"]),
    cmd("HGET", "key field", "Reads one field of a hash.", &[]),
    cmd("HGETALL", "key", "Reads all fields and values of a hash. Slow for a very large hash.", &[]),
    cmd("HINCRBY", "key field increment", "Adds an amount to a number in a hash.", &[]),
    cmd("HINCRBYFLOAT", "key field increment", "Adds a decimal amount to a number in a hash.", &[]),
    cmd("HKEYS", "key", "Lists all field names of a hash.", &[]),
    cmd("HLEN", "key", "Counts the fields of a hash.", &[]),
    cmd("HMGET", "key field [field ...]", "Reads several fields of a hash.", &[]),
    cmd("HMSET", "key field value [field value ...]", "Sets fields of a hash. HSET does the same.", &[]),
    cmd("HPERSIST", "key FIELDS numfields field [field ...]", "Stops fields of a hash from expiring.", &["FIELDS"]),
    cmd("HPEXPIRE", "key milliseconds [NX | XX | GT | LT] FIELDS numfields field [field ...]", "Deletes fields of a hash after a number of milliseconds.", &["NX", "XX", "GT", "LT", "FIELDS"]),
    cmd("HPEXPIREAT", "key unix-time-milliseconds [NX | XX | GT | LT] FIELDS numfields field [field ...]", "Deletes fields of a hash at a time in Unix milliseconds.", &["NX", "XX", "GT", "LT", "FIELDS"]),
    cmd("HPTTL", "key FIELDS numfields field [field ...]", "Shows how many milliseconds fields of a hash have left.", &["FIELDS"]),
    cmd("HRANDFIELD", "key [count [WITHVALUES]]", "Picks random fields of a hash.", &["WITHVALUES"]),
    cmd("HSCAN", "key cursor [MATCH pattern] [COUNT count] [NOVALUES]", "Reads a hash in small steps.", &["MATCH", "COUNT", "NOVALUES"]),
    cmd("HSET", "key field value [field value ...]", "Sets fields of a hash.", &[]),
    cmd("HSETNX", "key field value", "Sets a field of a hash if it does not exist yet.", &[]),
    cmd("HSTRLEN", "key field", "Shows the length of a value in a hash.", &[]),
    cmd("HTTL", "key FIELDS numfields field [field ...]", "Shows how many seconds fields of a hash have left.", &["FIELDS"]),
    cmd("HVALS", "key", "Lists all values of a hash.", &[]),
    cmd("INCR", "key", "Adds 1 to a number.", &[]),
    cmd("INCRBY", "key increment", "Adds an amount to a number.", &[]),
    cmd("INCRBYFLOAT", "key increment", "Adds a decimal amount to a number.", &[]),
    cmd("INFO", "[section [section ...]]", "Shows the state and the counters of the server.", &[]),
    cmd("JSON.ARRLEN", "key [path]", "Counts the items of an array in a JSON document.", &[]),
    cmd("JSON.DEL", "key [path]", "Deletes a JSON document, or a part of it.", &[]),
    cmd("JSON.GET", "key [INDENT indent] [NEWLINE newline] [SPACE space] [FORMAT <STRING | EXPAND1 | EXPAND>] [path [path ...]]", "Reads a JSON document, or parts of it.", &["INDENT", "NEWLINE", "SPACE", "FORMAT", "STRING", "EXPAND1", "EXPAND"]),
    cmd("JSON.OBJKEYS", "key [path]", "Lists the names in an object of a JSON document.", &[]),
    cmd("JSON.SET", "key path json [NX | XX] [FPHA <BF16 | FP16 | FP32 | FP64>] [FORMAT <STRING | JSON | BSON>]", "Sets a JSON document, or a part of it.", &["NX", "XX", "FPHA", "BF16", "FP16", "FP32", "FP64", "FORMAT", "STRING", "JSON", "BSON"]),
    cmd("JSON.TYPE", "key [path]", "Shows the type of a value in a JSON document.", &[]),
    cmd("KEYS", "pattern", "Lists all keys that match a pattern. It stops the whole server while it reads every key. SCAN does not.", &[]),
    cmd("LASTSAVE", "", "Shows when the data was last saved to disk.", &[]),
    cmd("LATENCY HISTORY", "event", "Shows the slow moments of one kind of event.", &[]),
    cmd("LATENCY LATEST", "", "Shows the last slow moment of each kind of event.", &[]),
    cmd("LCS", "key1 key2 [LEN] [IDX] [MINMATCHLEN min-match-len] [WITHMATCHLEN]", "Finds the longest text that two strings share.", &["LEN", "IDX", "MINMATCHLEN", "WITHMATCHLEN"]),
    cmd("LINDEX", "key index", "Reads one element of a list.", &[]),
    cmd("LINSERT", "key <BEFORE | AFTER> pivot element", "Adds an element before or after another one in a list.", &["BEFORE", "AFTER"]),
    cmd("LLEN", "key", "Counts the elements of a list.", &[]),
    cmd("LMOVE", "source destination <LEFT | RIGHT> <LEFT | RIGHT>", "Moves an element from one list to another.", &["LEFT", "RIGHT"]),
    cmd("LMPOP", "numkeys key [key ...] <LEFT | RIGHT> [COUNT count]", "Takes elements from the first list that has some.", &["LEFT", "RIGHT", "COUNT"]),
    cmd("LOLWUT", "[VERSION version]", "Draws a picture and shows the server version.", &["VERSION"]),
    cmd("LPOP", "key [count]", "Takes elements from the start of a list.", &[]),
    cmd("LPOS", "key element [RANK rank] [COUNT num-matches] [MAXLEN len]", "Finds the position of an element in a list.", &["RANK", "COUNT", "MAXLEN"]),
    cmd("LPUSH", "key element [element ...]", "Adds elements to the start of a list.", &[]),
    cmd("LPUSHX", "key element [element ...]", "Adds elements to the start of a list that exists.", &[]),
    cmd("LRANGE", "key start stop", "Reads a part of a list. 0 -1 reads all of it.", &[]),
    cmd("LREM", "key count element", "Deletes elements with this value from a list.", &[]),
    cmd("LSET", "key index element", "Replaces one element of a list.", &[]),
    cmd("LTRIM", "key start stop", "Keeps a part of a list and deletes the rest.", &[]),
    cmd("MEMORY DOCTOR", "", "Reports problems with the memory of the server.", &[]),
    cmd("MEMORY MALLOC-STATS", "", "Shows the counters of the memory allocator.", &[]),
    cmd("MEMORY PURGE", "", "Gives unused memory back to the system.", &[]),
    cmd("MEMORY STATS", "", "Shows what the server uses memory for.", &[]),
    cmd("MEMORY USAGE", "key [SAMPLES count]", "Shows how many bytes a key uses.", &["SAMPLES"]),
    cmd("MGET", "key [key ...]", "Reads several strings.", &[]),
    cmd("MODULE LIST", "", "Lists the loaded modules.", &[]),
    cmd("MODULE LOAD", "path [arg [arg ...]]", "Loads a module from a file on the server.", &[]),
    cmd("MODULE LOADEX", "path [CONFIG name value [CONFIG name value ...]] [ARGS arg [arg ...]]", "Loads a module with settings.", &["CONFIG", "ARGS"]),
    cmd("MODULE UNLOAD", "name", "Removes a module from the server.", &[]),
    cmd("MOVE", "key db", "Moves a key to another database.", &[]),
    cmd("MSET", "key value [key value ...]", "Sets several strings at once.", &[]),
    cmd("MSETNX", "key value [key value ...]", "Sets several strings if none of the keys exists.", &[]),
    cmd("OBJECT ENCODING", "key", "Shows how the server stores a value.", &[]),
    cmd("OBJECT FREQ", "key", "Shows how often a key is used. Needs an LFU eviction policy.", &[]),
    cmd("OBJECT HELP", "", "Lists the OBJECT commands.", &[]),
    cmd("OBJECT IDLETIME", "key", "Shows how many seconds a key was not used.", &[]),
    cmd("OBJECT REFCOUNT", "key", "Counts the references to a value.", &[]),
    cmd("PERSIST", "key", "Stops a key from expiring.", &[]),
    cmd("PEXPIRE", "key milliseconds [NX | XX | GT | LT]", "Deletes a key after a number of milliseconds.", &["NX", "XX", "GT", "LT"]),
    cmd("PEXPIREAT", "key unix-time-milliseconds [NX | XX | GT | LT]", "Deletes a key at a time in Unix milliseconds.", &["NX", "XX", "GT", "LT"]),
    cmd("PEXPIRETIME", "key", "Shows when a key expires, in Unix milliseconds.", &[]),
    cmd("PFADD", "key [element [element ...]]", "Adds elements to a HyperLogLog.", &[]),
    cmd("PFCOUNT", "key [key ...]", "Estimates how many different elements were added.", &[]),
    cmd("PFMERGE", "destkey [sourcekey [sourcekey ...]]", "Merges HyperLogLogs into one.", &[]),
    cmd("PING", "[message]", "Checks that the server answers.", &[]),
    cmd("PSETEX", "key milliseconds value", "Sets a string that expires after a number of milliseconds.", &[]),
    cmd("PTTL", "key", "Shows how many milliseconds a key has left.", &[]),
    cmd("PUBLISH", "channel message", "Sends a message to a channel.", &[]),
    cmd("PUBSUB CHANNELS", "[pattern]", "Lists the channels that have subscribers.", &[]),
    cmd("PUBSUB NUMPAT", "", "Counts the patterns that clients subscribe to.", &[]),
    cmd("PUBSUB NUMSUB", "[channel [channel ...]]", "Counts the subscribers of channels.", &[]),
    cmd("PUBSUB SHARDCHANNELS", "[pattern]", "Lists the shard channels that have subscribers.", &[]),
    cmd("PUBSUB SHARDNUMSUB", "[shardchannel [shardchannel ...]]", "Counts the subscribers of shard channels.", &[]),
    cmd("RANDOMKEY", "", "Picks a random key.", &[]),
    cmd("RENAME", "key newkey", "Renames a key. It replaces a key that has the new name.", &[]),
    cmd("RENAMENX", "key newkey", "Renames a key if the new name is free.", &[]),
    cmd("REPLICAOF", "<host port | NO ONE>", "Makes this server a copy of another one: it loses its own data. NO ONE ends that.", &["NO", "ONE"]),
    cmd("RESTORE", "key ttl serialized-value [REPLACE] [ABSTTL] [IDLETIME seconds] [FREQ frequency]", "Creates a key from the output of DUMP.", &["REPLACE", "ABSTTL", "IDLETIME", "FREQ"]),
    cmd("ROLE", "", "Shows if this server is a master or a replica.", &[]),
    cmd("RPOP", "key [count]", "Takes elements from the end of a list.", &[]),
    cmd("RPOPLPUSH", "source destination", "Moves the last element of a list to the start of another.", &[]),
    cmd("RPUSH", "key element [element ...]", "Adds elements to the end of a list.", &[]),
    cmd("RPUSHX", "key element [element ...]", "Adds elements to the end of a list that exists.", &[]),
    cmd("SADD", "key member [member ...]", "Adds members to a set.", &[]),
    cmd("SAVE", "", "Saves the data to disk. It stops the whole server until the save ends. BGSAVE does not.", &[]),
    cmd("SCAN", "cursor [MATCH pattern] [COUNT count] [TYPE type]", "Lists keys in small steps. Start with cursor 0.", &["MATCH", "COUNT", "TYPE"]),
    cmd("SCARD", "key", "Counts the members of a set.", &[]),
    cmd("SCRIPT EXISTS", "sha1 [sha1 ...]", "Checks if scripts are loaded.", &[]),
    cmd("SCRIPT FLUSH", "[ASYNC | SYNC]", "Removes all loaded scripts.", &["ASYNC", "SYNC"]),
    cmd("SCRIPT KILL", "", "Stops the script that runs now, if it has not written yet.", &[]),
    cmd("SCRIPT LOAD", "script", "Loads a script without running it.", &[]),
    cmd("SDIFF", "key [key ...]", "Lists members of the first set that no other set has.", &[]),
    cmd("SDIFFSTORE", "destination key [key ...]", "Stores the members of the first set that no other set has.", &[]),
    cmd("SET", "key value [NX | XX | IFEQ ifeq-value | IFNE ifne-value | IFDEQ ifdeq-digest | IFDNE ifdne-digest] [GET] [EX seconds | PX milliseconds | EXAT unix-time-seconds | PXAT unix-time-milliseconds | KEEPTTL]", "Sets a string. It replaces a value of any type.", &["NX", "XX", "IFEQ", "IFNE", "IFDEQ", "IFDNE", "GET", "EX", "PX", "EXAT", "PXAT", "KEEPTTL"]),
    cmd("SETBIT", "key offset value", "Sets one bit of a string.", &[]),
    cmd("SETEX", "key seconds value", "Sets a string that expires after a number of seconds.", &[]),
    cmd("SETNX", "key value", "Sets a string if the key does not exist yet.", &[]),
    cmd("SETRANGE", "key offset value", "Overwrites a part of a string.", &[]),
    cmd("SHUTDOWN", "[NOSAVE | SAVE] [NOW] [FORCE] [ABORT]", "Stops the server. All clients lose their connection.", &["NOSAVE", "SAVE", "NOW", "FORCE", "ABORT"]),
    cmd("SINTER", "key [key ...]", "Lists the members that all sets have.", &[]),
    cmd("SINTERCARD", "numkeys key [key ...] [LIMIT limit]", "Counts the members that all sets have.", &["LIMIT"]),
    cmd("SINTERSTORE", "destination key [key ...]", "Stores the members that all sets have.", &[]),
    cmd("SISMEMBER", "key member", "Checks if a set has a member.", &[]),
    cmd("SLAVEOF", "<host port | NO ONE>", "Old name of REPLICAOF: this server loses its own data.", &["NO", "ONE"]),
    cmd("SLOWLOG GET", "[count]", "Shows the last slow commands.", &[]),
    cmd("SLOWLOG LEN", "", "Counts the entries of the slow log.", &[]),
    cmd("SLOWLOG RESET", "", "Clears the slow log.", &[]),
    cmd("SMEMBERS", "key", "Lists all members of a set. Slow for a very large set.", &[]),
    cmd("SMISMEMBER", "key member [member ...]", "Checks if a set has each of the members.", &[]),
    cmd("SMOVE", "source destination member", "Moves a member from one set to another.", &[]),
    cmd("SORT", "key [BY pattern] [LIMIT offset count] [GET pattern [GET pattern ...]] [ASC | DESC] [ALPHA] [STORE destination]", "Sorts a list, a set or a sorted set. STORE saves the result.", &["BY", "LIMIT", "GET", "ASC", "DESC", "ALPHA", "STORE"]),
    cmd("SORT_RO", "key [BY pattern] [LIMIT offset count] [GET pattern [GET pattern ...]] [ASC | DESC] [ALPHA]", "Sorts a list, a set or a sorted set.", &["BY", "LIMIT", "GET", "ASC", "DESC", "ALPHA"]),
    cmd("SPOP", "key [count]", "Takes random members out of a set.", &[]),
    cmd("SPUBLISH", "shardchannel message", "Sends a message to a shard channel.", &[]),
    cmd("SRANDMEMBER", "key [count]", "Picks random members of a set.", &[]),
    cmd("SREM", "key member [member ...]", "Removes members from a set.", &[]),
    cmd("SSCAN", "key cursor [MATCH pattern] [COUNT count]", "Reads a set in small steps.", &["MATCH", "COUNT"]),
    cmd("STRLEN", "key", "Shows the length of a string in bytes.", &[]),
    cmd("SUBSTR", "key start end", "Old name of GETRANGE.", &[]),
    cmd("SUNION", "key [key ...]", "Lists the members that any of the sets has.", &[]),
    cmd("SUNIONSTORE", "destination key [key ...]", "Stores the members that any of the sets has.", &[]),
    cmd("SWAPDB", "index1 index2", "Swaps the keys of two databases.", &[]),
    cmd("TIME", "", "Shows the clock of the server.", &[]),
    cmd("TTL", "key", "Shows how many seconds a key has left.", &[]),
    cmd("TYPE", "key", "Shows the type of a key.", &[]),
    cmd("UNLINK", "key [key ...]", "Deletes keys and frees their memory in the background.", &[]),
    cmd("XACK", "key group id [id ...]", "Marks messages of a consumer group as done.", &[]),
    cmd("XADD", "key [NOMKSTREAM] [KEEPREF | DELREF | ACKED] [IDMPAUTO pid | IDMP pid iid] [<MAXLEN | MINID> [= | ~] threshold [LIMIT count]] <* | id> field value [field value ...]", "Adds a message to a stream. The ID * lets the server choose.", &["NOMKSTREAM", "KEEPREF", "DELREF", "ACKED", "IDMPAUTO", "IDMP", "MAXLEN", "MINID", "LIMIT"]),
    cmd("XAUTOCLAIM", "key group consumer min-idle-time start [COUNT count] [JUSTID]", "Takes over messages that another consumer left waiting.", &["COUNT", "JUSTID"]),
    cmd("XCLAIM", "key group consumer min-idle-time id [id ...] [IDLE ms] [TIME unix-time-milliseconds] [RETRYCOUNT count] [FORCE] [JUSTID] [LASTID lastid]", "Takes over the given messages from another consumer.", &["IDLE", "TIME", "RETRYCOUNT", "FORCE", "JUSTID", "LASTID"]),
    cmd("XDEL", "key id [id ...]", "Deletes messages from a stream.", &[]),
    cmd("XGROUP CREATE", "key group <id | $> [MKSTREAM] [ENTRIESREAD entries-read]", "Creates a consumer group.", &["MKSTREAM", "ENTRIESREAD"]),
    cmd("XGROUP CREATECONSUMER", "key group consumer", "Adds a consumer to a group.", &[]),
    cmd("XGROUP DELCONSUMER", "key group consumer", "Removes a consumer from a group.", &[]),
    cmd("XGROUP DESTROY", "key group", "Deletes a consumer group.", &[]),
    cmd("XGROUP SETID", "key group <id | $> [ENTRIESREAD entries-read]", "Sets the last ID that a group has read.", &["ENTRIESREAD"]),
    cmd("XINFO CONSUMERS", "key group", "Lists the consumers of a group.", &[]),
    cmd("XINFO GROUPS", "key", "Lists the consumer groups of a stream.", &[]),
    cmd("XINFO STREAM", "key [FULL [COUNT count]]", "Shows details of a stream.", &["FULL", "COUNT"]),
    cmd("XLEN", "key", "Counts the messages of a stream.", &[]),
    cmd("XPENDING", "key group [[IDLE min-idle-time] start end count [consumer]]", "Shows messages that were read but not marked as done.", &["IDLE"]),
    cmd("XRANGE", "key start end [COUNT count]", "Reads messages from the oldest to the newest. - + reads all.", &["COUNT"]),
    cmd("XREAD", "[COUNT count] [MAXCOUNT maxcount] [MAXSIZE maxsize] [BLOCK milliseconds] STREAMS key [key ...] id [id ...]", "Reads new messages of streams. BLOCK does not run here, because it holds the connection.", &["COUNT", "MAXCOUNT", "MAXSIZE", "STREAMS"]),
    cmd("XREADGROUP", "GROUP group consumer [COUNT count] [MAXCOUNT maxcount] [MAXSIZE maxsize] [BLOCK milliseconds] [CLAIM min-idle-time] [NOACK] STREAMS key [key ...] id [id ...]", "Reads messages as a consumer of a group. BLOCK does not run here, because it holds the connection.", &["GROUP", "COUNT", "MAXCOUNT", "MAXSIZE", "CLAIM", "NOACK", "STREAMS"]),
    cmd("XREVRANGE", "key end start [COUNT count]", "Reads messages from the newest to the oldest. + - reads all.", &["COUNT"]),
    cmd("XTRIM", "key <MAXLEN | MINID> [= | ~] threshold [LIMIT count] [KEEPREF | DELREF | ACKED]", "Deletes the oldest messages of a stream.", &["MAXLEN", "MINID", "LIMIT", "KEEPREF", "DELREF", "ACKED"]),
    cmd("ZADD", "key [NX | XX] [GT | LT] [CH] [INCR] score member [score member ...]", "Adds members to a sorted set, or changes their scores.", &["NX", "XX", "GT", "LT", "CH", "INCR"]),
    cmd("ZCARD", "key", "Counts the members of a sorted set.", &[]),
    cmd("ZCOUNT", "key min max", "Counts the members with a score in a range.", &[]),
    cmd("ZDIFF", "numkeys key [key ...] [WITHSCORES]", "Lists members of the first sorted set that no other one has.", &["WITHSCORES"]),
    cmd("ZDIFFSTORE", "destination numkeys key [key ...]", "Stores the members of the first sorted set that no other one has.", &[]),
    cmd("ZINCRBY", "key increment member", "Adds an amount to the score of a member.", &[]),
    cmd("ZINTER", "numkeys key [key ...] [WEIGHTS weight [weight ...]] [AGGREGATE <SUM | MIN | MAX | COUNT>] [WITHSCORES]", "Lists the members that all sorted sets have.", &["WEIGHTS", "AGGREGATE", "SUM", "MIN", "MAX", "COUNT", "WITHSCORES"]),
    cmd("ZINTERCARD", "numkeys key [key ...] [LIMIT limit]", "Counts the members that all sorted sets have.", &["LIMIT"]),
    cmd("ZINTERSTORE", "destination numkeys key [key ...] [WEIGHTS weight [weight ...]] [AGGREGATE <SUM | MIN | MAX | COUNT>]", "Stores the members that all sorted sets have.", &["WEIGHTS", "AGGREGATE", "SUM", "MIN", "MAX", "COUNT"]),
    cmd("ZLEXCOUNT", "key min max", "Counts the members in a range of names.", &[]),
    cmd("ZMPOP", "numkeys key [key ...] <MIN | MAX> [COUNT count]", "Takes members from the first sorted set that has some.", &["MIN", "MAX", "COUNT"]),
    cmd("ZMSCORE", "key member [member ...]", "Shows the scores of several members.", &[]),
    cmd("ZPOPMAX", "key [count]", "Takes the members with the highest scores.", &[]),
    cmd("ZPOPMIN", "key [count]", "Takes the members with the lowest scores.", &[]),
    cmd("ZRANGE", "key start stop [BYSCORE | BYLEX] [REV] [LIMIT offset count] [WITHSCORES]", "Reads a range of a sorted set. 0 -1 reads all of it.", &["BYSCORE", "BYLEX", "REV", "LIMIT", "WITHSCORES"]),
    cmd("ZRANGEBYLEX", "key min max [LIMIT offset count]", "Reads members in a range of names.", &["LIMIT"]),
    cmd("ZRANGEBYSCORE", "key min max [WITHSCORES] [LIMIT offset count]", "Reads members with a score in a range.", &["WITHSCORES", "LIMIT"]),
    cmd("ZRANGESTORE", "dst src min max [BYSCORE | BYLEX] [REV] [LIMIT offset count]", "Stores a range of a sorted set in another key.", &["BYSCORE", "BYLEX", "REV", "LIMIT"]),
    cmd("ZRANK", "key member [WITHSCORE]", "Shows the position of a member, from the lowest score.", &["WITHSCORE"]),
    cmd("ZREM", "key member [member ...]", "Removes members from a sorted set.", &[]),
    cmd("ZREMRANGEBYLEX", "key min max", "Removes members in a range of names.", &[]),
    cmd("ZREMRANGEBYRANK", "key start stop", "Removes members in a range of positions.", &[]),
    cmd("ZREMRANGEBYSCORE", "key min max", "Removes members with a score in a range.", &[]),
    cmd("ZREVRANGE", "key start stop [WITHSCORES]", "Reads a range from the highest score to the lowest.", &["WITHSCORES"]),
    cmd("ZREVRANGEBYLEX", "key max min [LIMIT offset count]", "Reads members in a range of names, backwards.", &["LIMIT"]),
    cmd("ZREVRANGEBYSCORE", "key max min [WITHSCORES] [LIMIT offset count]", "Reads members with a score in a range, highest first.", &["WITHSCORES", "LIMIT"]),
    cmd("ZREVRANK", "key member [WITHSCORE]", "Shows the position of a member, from the highest score.", &["WITHSCORE"]),
    cmd("ZSCAN", "key cursor [MATCH pattern] [COUNT count]", "Reads a sorted set in small steps.", &["MATCH", "COUNT"]),
    cmd("ZSCORE", "key member", "Shows the score of a member.", &[]),
    cmd("ZUNION", "numkeys key [key ...] [WEIGHTS weight [weight ...]] [AGGREGATE <SUM | MIN | MAX | COUNT>] [WITHSCORES]", "Lists the members that any of the sorted sets has.", &["WEIGHTS", "AGGREGATE", "SUM", "MIN", "MAX", "COUNT", "WITHSCORES"]),
    cmd("ZUNIONSTORE", "destination numkeys key [key ...] [WEIGHTS weight [weight ...]] [AGGREGATE <SUM | MIN | MAX | COUNT>]", "Stores the members that any of the sorted sets has.", &["WEIGHTS", "AGGREGATE", "SUM", "MIN", "MAX", "COUNT"]),
];

/// The command that a line starts with, and how many words its name has.
fn find_command(args: &[&KvBytes]) -> Option<(&'static RedisCommand, usize)> {
    let is = |at: usize, word: &str| args.get(at).is_some_and(|arg| same_word(arg, word));
    // From the end, because `COMMAND` stands before `COMMAND COUNT`.
    REDIS_COMMANDS
        .iter()
        .rfind(|command| match command.name.split_once(' ') {
            Some((word, subcommand)) => is(0, word) && is(1, subcommand),
            None => is(0, command.name),
        })
        .map(|command| (command, command.name.split(' ').count()))
}

fn same_word(arg: &KvBytes, word: &str) -> bool {
    arg.0.eq_ignore_ascii_case(word.as_bytes())
}

/// The commands `word …`, without that first word.
fn subcommands(word: &KvBytes) -> impl Iterator<Item = (&'static str, &'static RedisCommand)> {
    REDIS_COMMANDS.iter().filter_map(move |command| {
        let (first, subcommand) = command.name.split_once(' ')?;
        same_word(word, first).then_some((subcommand, command))
    })
}

// -----------------------------------------------------------------------------
// Syntax of the arguments
// -----------------------------------------------------------------------------

enum Node {
    Word(&'static str),
    Choice(Alternatives),
    Repeat(Alternatives),
    /// Optional groups. Each can stand once, in any order.
    Options(Vec<Alternatives>),
}

type Alternatives = Vec<Vec<Node>>;

fn syntax_words(args: &'static str) -> impl Iterator<Item = &'static str> {
    args.split_inclusive([' ', '[', ']', '<', '>'])
        .flat_map(|part| {
            let word = part.trim_end_matches([' ', '[', ']', '<', '>']);
            [word, part[word.len()..].trim_end()]
        })
        .filter(|word| !word.is_empty())
}

/// Reads up to the closing bracket. Also returns whether the brackets repeat.
fn parse_syntax(words: &mut impl Iterator<Item = &'static str>) -> (Alternatives, bool) {
    let mut alternatives = vec![Vec::new()];
    let mut repeats = false;
    while let Some(word) = words.next() {
        if word == "|" {
            alternatives.push(Vec::new());
            continue;
        }
        let sequence = alternatives.last_mut().expect("starts with one");
        match word {
            "]" | ">" => break,
            "..." => repeats = true,
            "<" => sequence.push(Node::Choice(parse_syntax(words).0)),
            "[" => match (parse_syntax(words), sequence.last_mut()) {
                ((group, true), _) => sequence.push(Node::Repeat(group)),
                ((group, false), Some(Node::Options(groups)))
                    if starts_with_keyword(&group) && starts_with_keyword(&groups[0]) =>
                {
                    groups.push(group);
                }
                ((group, false), _) => sequence.push(Node::Options(vec![group])),
            },
            word => sequence.push(Node::Word(word)),
        }
    }
    (alternatives, repeats)
}

fn starts_with_keyword(alternatives: &Alternatives) -> bool {
    alternatives.iter().all(|sequence| match sequence.first() {
        Some(Node::Word(word)) => is_keyword(word),
        Some(Node::Choice(choice)) => starts_with_keyword(choice),
        Some(Node::Repeat(_) | Node::Options(_)) | None => false,
    })
}

/// Whether a word of the syntax is typed as it is, and not the name of a value.
fn is_keyword(word: &str) -> bool {
    !word.contains(|c: char| c.is_ascii_lowercase())
}

/// A place in the syntax.
#[derive(Clone)]
struct Place<'a> {
    /// What can follow, the next one last. `Options` come with a bit for each group that is used.
    rest: Vec<(&'a Node, u64)>,
    /// How many keys must still come, once their number is known. After them comes no other key.
    keys_left: Option<usize>,
}

impl<'a> Place<'a> {
    fn then(&self, sequence: &'a [Node]) -> Self {
        let mut place = self.clone();
        place
            .rest
            .extend(sequence.iter().rev().map(|node| (node, 0)));
        place
    }

    /// Collects the words that can stand here, each with the place after it.
    fn next_words(mut self, out: &mut Vec<(&'static str, Self)>) {
        let Some((node, used)) = self.rest.pop() else {
            return;
        };
        match node {
            Node::Word(word) => {
                let is_key = KEY_NAMES.contains(word);
                if self.keys_left.is_none_or(|left| (left > 0) == is_key) {
                    out.push((word, self));
                }
            }
            Node::Choice(alternatives) => {
                for sequence in alternatives {
                    self.then(sequence).next_words(out);
                }
            }
            Node::Repeat(alternatives) => {
                let mut again = self.clone();
                again.rest.push((node, 0));
                for sequence in alternatives {
                    again.then(sequence).next_words(out);
                }
                self.next_words(out);
            }
            Node::Options(groups) => {
                for (ix, group) in groups.iter().enumerate() {
                    if used & (1 << ix) == 0 {
                        let mut others = self.clone();
                        others.rest.push((node, used | (1 << ix)));
                        for sequence in group {
                            others.then(sequence).next_words(out);
                        }
                    }
                }
                self.next_words(out);
            }
        }
    }

    /// Whether nothing must follow.
    fn can_end(&self) -> bool {
        self.keys_left.is_none_or(|left| left == 0)
            && self.rest.iter().all(|(node, _)| match node {
                Node::Repeat(_) | Node::Options(_) => true,
                Node::Word(_) | Node::Choice(_) => false,
            })
    }

    /// Goes on after `word`, which has the value `arg` and `more` arguments behind it.
    fn after(mut self, word: &str, arg: &KvBytes, more: usize) -> Option<Self> {
        if word == "numkeys" {
            self.keys_left = Some(arg.as_utf8()?.parse().ok()?);
        } else if word == "STREAMS" {
            // As many keys as IDs. An odd number is a line that is not complete.
            self.keys_left = Some(more.div_ceil(2));
        } else if let Some(left) = &mut self.keys_left
            && KEY_NAMES.contains(&word)
        {
            *left -= 1;
        }
        Some(self)
    }
}

struct Allowed {
    /// The words of the syntax that can stand here. None after a value that does not fit.
    words: Vec<&'static str>,
    /// Whether the command can also end before this argument.
    end: bool,
}

/// What the syntax `args` allows at each of `values`.
fn allowed_words(args: &'static str, values: &[&KvBytes]) -> Vec<Allowed> {
    let syntax = parse_syntax(&mut syntax_words(args)).0;
    let start = Place {
        rest: Vec::new(),
        keys_left: None,
    };
    let mut places: Vec<Place> = syntax.iter().map(|sequence| start.then(sequence)).collect();
    let mut allowed = Vec::with_capacity(values.len());
    for (ix, value) in values.iter().enumerate() {
        let mut next = Vec::new();
        let end = places.iter().any(Place::can_end);
        for place in places {
            place.next_words(&mut next);
        }
        allowed.push(Allowed {
            words: next.iter().map(|(word, _)| *word).collect(),
            end,
        });
        let keyword = |word: &str| is_keyword(word) && same_word(value, word);
        let has_keyword = next.iter().any(|(word, _)| keyword(word));
        places = next
            .into_iter()
            .filter(|(word, _)| match has_keyword {
                true => keyword(word),
                false => !is_keyword(word),
            })
            .filter_map(|(word, place)| place.after(word, value, values.len() - ix - 1))
            .collect();
    }
    allowed
}

// -----------------------------------------------------------------------------
// Completion
// -----------------------------------------------------------------------------

/// The argument that the cursor is in, or that starts there.
pub struct RedisCursor<'a> {
    /// The part of the text that an accepted suggestion replaces: the argument up to the cursor,
    /// and its closing quote if nothing else follows.
    pub replace: Range<usize>,
    replaced: &'a str,
    /// The arguments of the line. The one at the cursor ends there.
    args: Vec<KvBytes>,
    at: usize,
}

impl<'a> RedisCursor<'a> {
    /// `None` where nothing can be completed.
    pub fn at(text: &'a str, offset: usize) -> Option<Self> {
        let (range, _) =
            redis_lines(text).find(|(line, _)| line.start <= offset && offset <= line.end)?;
        let line = &text[range.clone()];
        let cursor = offset - range.start;
        let before = line.get(..cursor)?;
        if is_redis_note(line) {
            return None;
        }
        let (mut args, error) = scan_cli_args(before);
        if error.is_some() && !args.last().is_some_and(|arg| arg.open) {
            return None;
        }
        let all = scan_cli_args(line).0;
        let mut replace = cursor..cursor;
        let mut value = KvBytes(Vec::new());
        if let Some(arg) = args.pop_if(|arg| arg.range.end == cursor) {
            let whole = all.iter().find(|a| a.range.start == arg.range.start)?;
            let closing_quote = arg.open && !whole.open && whole.range.end == cursor + 1;
            replace = arg.range.start..cursor + usize::from(closing_quote);
            let raw = &before[arg.range.clone()];
            if whole.range.end != replace.end || is_closed(raw, &arg) || ends_in_escape(raw, &arg) {
                return None;
            }
            value = arg.value;
        } else if line[cursor..].starts_with(|c: char| !c.is_whitespace()) {
            return None;
        }
        let at = args.len();
        let after = all.into_iter().filter(|arg| arg.range.start >= cursor);
        Some(Self {
            replaced: &line[replace.clone()],
            replace: range.start + replace.start..range.start + replace.end,
            args: args
                .into_iter()
                .map(|arg| arg.value)
                .chain([value])
                .chain(after.map(|arg| arg.value))
                .collect(),
            at,
        })
    }

    /// Whether the menu opens here by itself. After a space it does so only at the end of a line
    /// whose command still needs an argument, so that Enter adds nothing to a finished one.
    pub fn opens_menu(&self) -> bool {
        let args: Vec<&KvBytes> = self.args.iter().collect();
        let at_end = self.at + 1 == args.len();
        !self.replaced.is_empty()
            || at_end
                && find_command(&args[..self.at]).is_none_or(|(command, words)| {
                    !allowed_words(command.args, &args[words..])[self.at - words].end
                })
    }

    /// The summary of the command or subcommand `label`, if that is offered here.
    pub fn summary(&self, label: &str) -> Option<&'static str> {
        let label = KvBytes(label.into());
        let words = match self.at {
            0 => vec![&label],
            1 => vec![&self.args[0], &label],
            _ => return None,
        };
        let (command, count) = find_command(&words)?;
        (count == words.len()).then_some(command.summary)
    }

    fn complete<'k>(&self, keys: impl IntoIterator<Item = &'k KvBytes>) -> Vec<SqlSuggestion> {
        let typed = &self.args[self.at];
        let fits = |word: &str| {
            let start = word.as_bytes().get(..typed.0.len());
            start.is_some_and(|start| start.eq_ignore_ascii_case(&typed.0))
        };
        let name = |label: &str, command: &RedisCommand| SqlSuggestion {
            label: label.into(),
            kind: SuggestionKind::Function,
            detail: (!command.args.is_empty()).then(|| command.args.into()),
        };
        let mut found: Vec<SqlSuggestion> = Vec::new();
        if self.at == 0 {
            if !typed.0.is_empty() {
                let commands = REDIS_COMMANDS.iter().filter(|command| fits(command.name));
                found.extend(commands.map(|command| name(command.name, command)));
            }
        } else if self.at == 1 && subcommands(&self.args[0]).next().is_some() {
            let offered = subcommands(&self.args[0]).filter(|(word, _)| fits(word));
            found.extend(offered.map(|(word, command)| name(word, command)));
        } else {
            let args: Vec<&KvBytes> = self.args.iter().collect();
            let (command, words) = match find_command(&args) {
                Some(command) => command,
                None => return Vec::new(),
            };
            let allowed = allowed_words(command.args, &args[words..])
                .swap_remove(self.at - words)
                .words;
            if allowed.iter().any(|word| KEY_NAMES.contains(word)) {
                let is_typed = !self.replaced.is_empty();
                let others = keys.into_iter().filter(|key| !is_typed || *key != typed);
                let key = |label: String, detail: Option<&str>| SqlSuggestion {
                    label,
                    kind: SuggestionKind::Table,
                    detail: detail.map(Into::into),
                };
                let others = first_keys(others, typed);
                // The menu selects its first row, and Enter must not change the key of a command.
                if is_typed && !others.is_empty() {
                    found.push(key(self.replaced.into(), Some("as typed")));
                }
                found.extend(others.into_iter().map(|other| key(other.to_token(), None)));
            }
            let options = allowed
                .iter()
                .filter(|word| command.options.contains(word) && fits(word));
            found.extend(options.map(|word| SqlSuggestion {
                label: word.to_string(),
                kind: SuggestionKind::Keyword,
                detail: None,
            }));
        }
        found.truncate(MAX_SUGGESTIONS);
        // Enter makes a new line if the only suggestion changes nothing.
        found.retain({
            let only = found.len() == 1;
            move |s| !only || s.label != self.replaced
        });
        found
    }
}

/// Whether `raw`, which is `arg`, ends with a closing quote.
fn is_closed(raw: &str, arg: &CliArg) -> bool {
    let before = raw.strip_suffix(['"', '\'']);
    !arg.open
        && before.is_some_and(|before| scan_cli_args(before).0.last().is_some_and(|arg| arg.open))
}

/// Whether `raw`, which ends with `arg`, stops inside an escape: then the next characters change
/// what is already there. `\` changes an `n`, and `\x` changes two digits.
fn ends_in_escape(raw: &str, arg: &CliArg) -> bool {
    ["n", "00"].iter().any(|more| {
        let (longer, _) = scan_cli_args(&format!("{raw}{more}"));
        longer[0].value.0 != [&arg.value.0, more.as_bytes()].concat()
    })
}

/// The first keys in byte order that start with `typed`.
fn first_keys<'k>(
    keys: impl IntoIterator<Item = &'k KvBytes>,
    typed: &KvBytes,
) -> BTreeSet<&'k KvBytes> {
    // Comparing with an empty prefix takes 10 times as long as this check.
    let all = typed.0.is_empty();
    let mut first = BTreeSet::new();
    for key in keys {
        if (all || key.0.starts_with(&typed.0))
            && (first.len() < MAX_SUGGESTIONS || first.last().is_some_and(|last| key < *last))
        {
            first.insert(key);
            if first.len() > MAX_SUGGESTIONS {
                first.pop_last();
            }
        }
    }
    first
}

/// Completes the command line at `offset` in `text`. Commands, subcommands and options are offered
/// in upper case, keys as one quoted argument.
pub fn complete_redis<'k>(
    keys: impl IntoIterator<Item = &'k KvBytes>,
    text: &str,
    offset: usize,
) -> Vec<SqlSuggestion> {
    RedisCursor::at(text, offset).map_or_else(Vec::new, |cursor| cursor.complete(keys))
}

// -----------------------------------------------------------------------------
// Highlighting
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedisToken {
    Command,
    Key,
    Option,
    Number,
    String,
}

/// The kind of each argument of `line`, with its byte range. A command that is not in the table
/// gets no token.
pub fn redis_tokens(line: &str) -> Vec<(Range<usize>, RedisToken)> {
    if is_redis_note(line) {
        return Vec::new();
    }
    let args = scan_cli_args(line).0;
    let values: Vec<&KvBytes> = args.iter().map(|arg| &arg.value).collect();
    let Some(first) = values.first() else {
        return Vec::new();
    };
    let (words, allowed) = match find_command(&values) {
        Some((command, words)) => (words, allowed_words(command.args, &values[words..])),
        None => (usize::from(subcommands(first).next().is_some()), Vec::new()),
    };
    let token = |ix: usize, arg: &CliArg| {
        if ix < words {
            return Some(RedisToken::Command);
        }
        if ix == 0 {
            return None;
        }
        let allowed = allowed
            .get(ix - words)
            .map_or(&[][..], |allowed| &allowed.words);
        let option = |word: &&str| is_keyword(word) && same_word(&arg.value, word);
        Some(if allowed.iter().any(option) {
            RedisToken::Option
        } else if allowed.iter().any(|word| KEY_NAMES.contains(word)) {
            RedisToken::Key
        } else if is_number(&line[arg.range.clone()]) {
            RedisToken::Number
        } else {
            RedisToken::String
        })
    };
    args.iter()
        .enumerate()
        .filter_map(|(ix, arg)| Some((arg.range.clone(), token(ix, arg)?)))
        .collect()
}

/// Also `inf` and `nan` parse as `f64`.
fn is_number(text: &str) -> bool {
    text.contains(|c: char| c.is_ascii_digit()) && text.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use manta_core::classifier::StatementKind;
    use manta_core::classifier::redis::{
        DDL_ADMIN_COMMANDS, FirstKey, READ_ONLY_COMMANDS, WRITE_COMMANDS, classify_redis,
        first_key, parse_cli_args,
    };

    use super::*;

    /// The commands that the classifier matches by subcommand.
    const WITH_SUBCOMMANDS: &[&str] = &[
        "ACL CAT",
        "ACL DELUSER",
        "ACL GETUSER",
        "ACL LIST",
        "ACL LOAD",
        "ACL LOG",
        "ACL SAVE",
        "ACL SETUSER",
        "ACL USERS",
        "ACL WHOAMI",
        "CLIENT GETNAME",
        "CLIENT ID",
        "CLIENT INFO",
        "CLIENT KILL",
        "CLIENT LIST",
        "COMMAND",
        "COMMAND COUNT",
        "COMMAND DOCS",
        "COMMAND GETKEYS",
        "COMMAND INFO",
        "COMMAND LIST",
        "CONFIG GET",
        "CONFIG RESETSTAT",
        "CONFIG REWRITE",
        "CONFIG SET",
        "FUNCTION DELETE",
        "FUNCTION FLUSH",
        "FUNCTION LIST",
        "FUNCTION LOAD",
        "FUNCTION RESTORE",
        "FUNCTION STATS",
        "LATENCY HISTORY",
        "LATENCY LATEST",
        "MEMORY DOCTOR",
        "MEMORY MALLOC-STATS",
        "MEMORY PURGE",
        "MEMORY STATS",
        "MEMORY USAGE",
        "OBJECT ENCODING",
        "OBJECT FREQ",
        "OBJECT HELP",
        "OBJECT IDLETIME",
        "OBJECT REFCOUNT",
        "PUBSUB CHANNELS",
        "PUBSUB NUMPAT",
        "PUBSUB NUMSUB",
        "PUBSUB SHARDCHANNELS",
        "PUBSUB SHARDNUMSUB",
        "SCRIPT EXISTS",
        "SCRIPT FLUSH",
        "SCRIPT KILL",
        "SCRIPT LOAD",
        "SLOWLOG GET",
        "SLOWLOG LEN",
        "SLOWLOG RESET",
    ];

    fn keys(names: &[&str]) -> Vec<KvBytes> {
        names.iter().map(|n| KvBytes(n.as_bytes().into())).collect()
    }

    /// Completes at the `|` in `text`.
    fn complete(names: &[&str], text: &str) -> Vec<String> {
        let offset = text.find('|').unwrap();
        labels(&keys(names), &text.replacen('|', "", 1), offset)
    }

    fn labels(keys: &[KvBytes], text: &str, offset: usize) -> Vec<String> {
        complete_redis(keys, text, offset)
            .into_iter()
            .map(|s| s.label)
            .collect()
    }

    /// The text after the last suggestion at `|` is accepted: the first one can be the typed text.
    fn accept(keys: &[KvBytes], text: &str) -> String {
        let offset = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        let label = labels(keys, &text, offset).pop().unwrap();
        replaced(&text, offset, &label)
    }

    fn replaced(text: &str, offset: usize, label: &str) -> String {
        let mut text = text.to_string();
        text.replace_range(RedisCursor::at(&text, offset).unwrap().replace, label);
        text
    }

    /// The text after Enter at the end of `line`, without a new line.
    fn enter(keys: &[KvBytes], line: &str) -> String {
        let opens = RedisCursor::at(line, line.len()).is_some_and(|cursor| cursor.opens_menu());
        match labels(keys, line, line.len()).first() {
            Some(label) if opens => replaced(line, line.len(), label),
            _ => line.into(),
        }
    }

    /// The shortest line for `command`: no optional part, and the first of each choice.
    fn example(command: &RedisCommand) -> String {
        let mut line = command.name.to_string();
        let (mut optional, mut choices) = (0, Vec::new());
        for word in syntax_words(command.args) {
            match word {
                "[" => optional += 1,
                "]" => optional -= 1,
                "<" => choices.push(false),
                ">" => drop(choices.pop()),
                "|" if optional == 0 => *choices.last_mut().unwrap() = true,
                _ if optional > 0 || choices.contains(&true) => {}
                "numkeys" => line.push_str(" 1"),
                word => line.extend([" ", word]),
            }
        }
        line
    }

    fn tokens(line: &str) -> Vec<(&str, RedisToken)> {
        redis_tokens(line)
            .into_iter()
            .map(|(range, token)| (&line[range], token))
            .collect()
    }

    fn found(line: &str, wanted: RedisToken) -> Vec<&str> {
        tokens(line)
            .into_iter()
            .filter(|(_, token)| *token == wanted)
            .map(|(text, _)| text)
            .collect()
    }

    #[test]
    fn every_command_is_classified() {
        for command in REDIS_COMMANDS {
            let line = example(command);
            let kind = classify_redis(&line).kind;
            assert!(
                !matches!(kind, StatementKind::Unknown | StatementKind::SessionSwitch),
                "{line}: {kind:?}"
            );
        }
    }

    /// In Redis Cluster, the first key decides which node gets the command.
    #[test]
    fn the_first_key_is_where_the_syntax_has_it() {
        for command in REDIS_COMMANDS {
            let line = example(command);
            let args = parse_cli_args(&line).unwrap();
            let key = redis_tokens(&line).iter().position(|(_, token)| *token == RedisToken::Key);
            let expected = match command.name {
                "SPUBLISH" => FirstKey::At(1),
                // The `HELP` stands where the others have a key.
                "OBJECT HELP" => FirstKey::Incomplete,
                // The example says that one key follows, but the keys are optional.
                "EVAL" | "EVALSHA" | "FCALL" => FirstKey::Incomplete,
                _ => key.map_or(FirstKey::None, FirstKey::At),
            };
            assert_eq!(first_key(&args), expected, "{line}");
        }
        for line in ["EVAL script 1 k", "EVALSHA sha1 2 k l", "FCALL function 1 k"] {
            assert_eq!(first_key(&parse_cli_args(line).unwrap()), FirstKey::At(3), "{line}");
        }
    }

    /// Asks the server where it sees the keys. It runs none of the commands.
    #[tokio::test]
    #[ignore = "needs MANTA_TEST_REDIS_URL"]
    async fn live_the_server_finds_the_same_first_key() {
        use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
        use manta_core::driver::{DriverAdapter as _, Value};

        let url = std::env::var("MANTA_TEST_REDIS_URL").expect("MANTA_TEST_REDIS_URL is not set");
        let (host, port) = url.trim_start_matches("redis://").rsplit_once(':').unwrap();
        let mut cfg = ConnectionConfig::new("live", EngineKind::Redis, EnvTag::Local);
        (cfg.host, cfg.port) = (Some(host.into()), Some(port.parse().unwrap()));
        let known_hosts = std::env::temp_dir().join("manta-redis-live-kh");
        let ssh = manta_drivers::ssh::SshTunnelManager::new(Vec::new(), known_hosts);
        let secrets = ResolvedSecrets::default();
        let driver =
            manta_drivers::redis::RedisDriver::connect(&cfg, &secrets, std::sync::Arc::new(ssh));
        let driver = driver.await.unwrap();

        let (mut same, mut wrong, mut unknown) = (0, Vec::new(), Vec::new());
        // Not a key for the server, but the slot of the argument decides about them too.
        let others = ["CLUSTER KEYSLOT", "SPUBLISH"];
        let commands = REDIS_COMMANDS.iter().filter(|command| !others.contains(&command.name));
        let examples = commands.map(|command| match command.name {
            "EVAL" | "EVALSHA" | "FCALL" => format!("{} the:key", example(command)),
            _ => example(command),
        });
        for line in examples {
            let args = parse_cli_args(&line).unwrap();
            let ours = match first_key(&args) {
                FirstKey::At(i) => Some(args[i].display()),
                _ => None,
            };
            match driver.execute_read("db1", &format!("COMMAND GETKEYS {line}"), None).await {
                Ok(keys) => match &keys.rows[0][1] {
                    Value::Text(key) if Some(key) == ours.as_ref() => same += 1,
                    key => wrong.push(format!("{line}: {ours:?}, the server says {key}")),
                },
                Err(e) if e.to_string().contains("no key arguments") => match ours {
                    None => same += 1,
                    Some(_) => wrong.push(format!("{line}: {ours:?}, the server sees no key")),
                },
                Err(e) => unknown.push(format!("{line}: {e}")),
            }
        }
        println!("{same} agree. No answer:\n{}", unknown.join("\n"));
        println!("Not the same:\n{}", wrong.join("\n"));
        assert!(wrong.is_empty());
        assert!(unknown.is_empty());
    }

    #[test]
    fn the_table_covers_the_commands_of_the_classifier() {
        let names: Vec<&str> = REDIS_COMMANDS.iter().map(|c| c.name).collect();
        assert!(names.is_sorted_by(|a, b| a < b));
        let mut expected = BTreeSet::from_iter(WITH_SUBCOMMANDS.iter().copied());
        for name in [READ_ONLY_COMMANDS, WRITE_COMMANDS, DDL_ADMIN_COMMANDS].concat() {
            let subcommands = format!("{name} ");
            let before = expected.len();
            expected.extend(
                names
                    .iter()
                    .filter(|n| **n == name || n.starts_with(&subcommands)),
            );
            assert!(expected.len() > before, "{name} is not in the table");
        }
        assert_eq!(names, Vec::from_iter(expected));
    }

    #[test]
    fn options_are_the_words_in_upper_case() {
        for command in REDIS_COMMANDS {
            let mut words: Vec<&str> = syntax_words(command.args)
                .filter(|w| is_keyword(w) && w.contains(|c: char| c.is_ascii_uppercase()))
                // The app refuses to block.
                .filter(|w| *w != "BLOCK")
                .collect();
            let mut seen = BTreeSet::new();
            words.retain(|w| seen.insert(*w));
            assert_eq!(command.options, words, "{}", command.name);
        }
    }

    #[test]
    fn dangerous_commands_say_what_they_do_to_the_server() {
        for name in ["KEYS", "FLUSHALL", "FLUSHDB", "SHUTDOWN", "SAVE"] {
            let command = REDIS_COMMANDS.iter().find(|c| c.name == name).unwrap();
            let summary = command.summary;
            assert!(
                summary.contains("server") || summary.contains("every key"),
                "{summary}"
            );
        }
    }

    #[test]
    fn completes_command_subcommand_option_and_key() {
        assert!(complete(&[], "HG|").contains(&"HGET".into()));
        assert!(complete(&[], "hg|").contains(&"HGET".into()));
        assert!(complete(&[], "conf|").contains(&"CONFIG GET".into()));
        assert!(complete(&[], "CONFIG |").contains(&"GET".into()));
        assert_eq!(complete(&[], "config re|"), ["RESETSTAT", "REWRITE"]);
        assert!(complete(&[], "SET k v |").contains(&"EX".into()));
        assert_eq!(complete(&[], "SET k v ex|"), ["EX", "EXAT"]);
        assert_eq!(complete(&["other", "user:1"], "GET us|"), ["us", "user:1"]);
        assert_eq!(complete(&["b", "a"], "GET |"), ["a", "b"]);
        assert_eq!(complete(&["User"], "GET us|"), [""; 0]);
    }

    #[test]
    fn a_command_shows_its_arguments_and_summary() {
        let shown = |text: &str, label: &str| {
            let suggestions = complete_redis(&[], text, text.len());
            let item = suggestions.into_iter().find(|s| s.label == label).unwrap();
            let cursor = RedisCursor::at(text, text.len()).unwrap();
            (item.detail, cursor.summary(label))
        };
        let (args, summary) = shown("HGE", "HGET");
        assert_eq!(args.as_deref(), Some("key field"));
        assert_eq!(summary, Some("Reads one field of a hash."));
        let (args, summary) = shown("config ", "GET");
        assert_eq!(args.as_deref(), Some("parameter [parameter ...]"));
        assert!(summary.unwrap().starts_with("Reads server settings."));
        assert_eq!(shown("SET k v ", "GET"), (None, None));
        assert_eq!(shown("DBS", "DBSIZE").0, None);
    }

    #[test]
    fn completion_uses_only_the_current_line() {
        assert_eq!(complete(&["k"], "CONFIG \nGET |"), ["k"]);
        assert_eq!(complete(&["k"], "GET |\nSET k v"), ["k"]);
        assert_eq!(complete(&["k"], "SET \"a\r\nGET |\r\nGET x"), ["k"]);
        assert_eq!(complete(&["k"], "\u{feff}GET |"), ["k"]);
        assert_eq!(complete(&[], "CONFIG \n|"), [""; 0]);
        assert_eq!(
            accept(&keys(&["k1"]), "GET a\r\nGET k|\r\n"),
            "GET a\r\nGET k1\r\n"
        );
    }

    #[test]
    fn nothing_is_offered_where_nothing_fits() {
        for text in [
            "|",
            " |",
            "SET k |",
            "SET k E|",
            "SET k \"a |",
            "SET k \"a E|\"",
            "GET k |",
            "# GET |",
            "  # GET |",
            "// GET |",
            "NOPE |",
            "CONFIG NOPE |",
            "BLPOP |",
            "EVAL s x |",
            "EVAL s 1 k |",
            "XREAD STREAMS k |",
            "GET |k",
            "ACL SETUSER |",
            "SUBSCR|",
            "CLIENT SETN|",
            "XREAD BLO|",
        ] {
            assert_eq!(complete(&["k", "k2"], text), [""; 0], "{text}");
        }
        // The whole word is there already, so that Enter makes a new line.
        assert_eq!(complete(&[], "DBSIZE|"), [""; 0]);
        assert_eq!(complete(&["k"], "GET k|"), [""; 0]);
        assert_eq!(complete(&[], "dbsize|"), ["DBSIZE"]);
    }

    #[test]
    fn a_typed_key_stays_unless_the_user_chooses_another() {
        assert_eq!(complete(&["k2", "k"], "GET k|"), ["k", "k2"]);
        assert_eq!(complete(&["k", "k2"], "GET \"k|\""), ["\"k\"", "k2"]);
        assert_eq!(complete(&["k", "k2"], "GET 'k|"), ["'k", "k2"]);
        assert_eq!(complete(&["k", "k2"], "GET \"|\""), ["\"\"", "k", "k2"]);
        let offered = complete_redis(&keys(&["k2"]), "GET k", 5);
        assert_eq!(offered[0].detail.as_deref(), Some("as typed"));
        assert_eq!(offered[1].detail, None);

        let loaded = keys(&["user:10", "user:11", "my key", "zzz"]);
        for line in [
            "RENAME tmp user:1",
            "COPY tmp user:1",
            "DEL user:1",
            "DEL \"user:1\"",
            "DEL \"user:1",
            "DEL user:10",
            "DEL my",
            "DEL user:10 ",
            "EXPIRE k 10 ",
            "SET k v ",
        ] {
            assert_eq!(enter(&loaded, line), line);
        }
    }

    #[test]
    fn the_first_suggestion_never_changes_a_typed_key() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let parts = ["k", "k:", "1", "đ", "\\ ", "\"", "'", "EX", "\\x6b", "\\"];
        let loaded = keys(&[
            "k", "k:1", "k:11", "k1", "kk", "đ1", "đ", " k", "EX1", "EXEX", "'k",
        ]);
        let values =
            |line: &str| Vec::from_iter(scan_cli_args(line).0.into_iter().map(|a| a.value));
        let mut offered = 0;
        for _ in 0..5_000 {
            let command = &REDIS_COMMANDS[random(REDIS_COMMANDS.len())];
            let mut line = example(command);
            let mut places = redis_tokens(&line);
            places.retain(|(_, token)| *token == RedisToken::Key);
            if places.is_empty() {
                continue;
            }
            line.truncate(places[random(places.len())].0.start);
            for _ in 0..=random(4) {
                line.push_str(parts[random(parts.len())]);
            }
            offered += usize::from(!labels(&loaded, &line, line.len()).is_empty());
            // A line can end after the key: then Enter can add the next argument.
            let after = enter(&loaded, &line);
            assert!(
                values(&after).starts_with(&values(&line)),
                "{line}: {after}"
            );
        }
        assert!(offered > 500, "{offered}");
    }

    #[test]
    fn the_menu_opens_after_a_space_only_for_a_missing_argument() {
        let opens = |text: &str| {
            let offset = text.find('|').unwrap_or(text.len());
            let text = text.replacen('|', "", 1);
            RedisCursor::at(&text, offset).unwrap().opens_menu()
        };
        for text in [
            "GET ",
            "CONFIG ",
            "RENAME a ",
            "LMPOP 1 k ",
            "EVAL s 2 a ",
            "XREAD STREAMS ",
            "SET k v E",
            "DEL a b",
            "RENAME a |  ",
            "RENAME a |\r\nGET b",
            "DEL a| b",
        ] {
            assert!(opens(text), "{text}");
        }
        for text in [
            "DEL user:10 ",
            "EXPIRE k 10 ",
            "SET k v ",
            "MSET a 1 ",
            "EVAL s 1 a ",
            "COMMAND ",
            "ACL LOG ",
            "DBSIZE ",
            "DEL | b",
            "RENAME a | b",
            "ZADD k | 1 m",
        ] {
            assert!(!opens(text), "{text}");
        }
    }

    #[test]
    fn nothing_is_offered_inside_or_after_an_argument() {
        for text in [
            "GET us|er:10",
            "GET user:1|0",
            "GET \"my| old key\"",
            "GET \"my| old key",
            "GET \"my|\"x",
            "GET it|x",
            "GET \"user:1\"|",
            "GET 'user:1'|",
            "GET a'user:1'|",
            "GET \"\"|",
            "HG|ET",
            "\"HGE\"|",
            "CONFIG RE|SET",
            "CONFIG \"RE\"|",
            "SET k v E|X",
            "SET k v \"E\"|",
        ] {
            let keys = ["user:10", "my key", "it's", "auser:10"];
            assert_eq!(complete(&keys, text), [""; 0], "{text}");
        }
        assert_eq!(
            complete(&["my\"key"], r#"GET my\"|"#),
            [r#"my\""#, r#""my\"key""#]
        );
    }

    #[test]
    fn replicas_lose_their_data() {
        for name in ["REPLICAOF", "SLAVEOF"] {
            let command = REDIS_COMMANDS.iter().find(|c| c.name == name).unwrap();
            assert!(command.summary.contains("loses its own data"));
        }
    }

    #[test]
    fn options_are_offered_once_and_in_any_order() {
        let options = complete(&[], "SET k v EX 10 |");
        assert!(options.contains(&"NX".into()) && !options.contains(&"PX".into()));
        assert_eq!(complete(&[], "SET k v NX GET EX 10 |"), [""; 0]);
        assert_eq!(complete(&[], "LMPOP 1 k |"), ["LEFT", "RIGHT"]);
        assert_eq!(complete(&[], "ZRANGE k 0 -1 LIMIT 0 1 r|"), ["REV"]);
    }

    #[test]
    fn at_most_fifty_keys_in_order_without_repeats() {
        let names: Vec<String> = (0..300).rev().map(|n| format!("k:{n:03}")).collect();
        let keys = keys(&Vec::from_iter(names.iter().map(String::as_str)));
        let offered = complete_redis(keys.iter().chain(&keys), "GET k", 5);
        let mut expected = vec!["k".to_string()];
        expected.extend((0..49).map(|n| format!("k:{n:03}")));
        assert_eq!(
            Vec::from_iter(offered.into_iter().map(|s| s.label)),
            expected
        );
    }

    #[test]
    fn keys_with_spaces_complete_quoted() {
        let keys = keys(&["my key", "đơn hàng/{1}", "it's"]);
        assert_eq!(accept(&keys, "GET my|"), r#"GET "my key""#);
        assert_eq!(accept(&keys, r#"GET "my k|"#), r#"GET "my key""#);
        assert_eq!(accept(&keys, r#"GET "my k|""#), r#"GET "my key""#);
        assert_eq!(accept(&keys, r#"DEL "my k|" b"#), r#"DEL "my key" b"#);
        assert_eq!(accept(&keys, "GET 'my k|'"), r#"GET "my key""#);
        assert_eq!(accept(&keys, r"GET my\ |"), r#"GET "my key""#);
        assert_eq!(accept(&keys, r#"GET "đơn h|""#), r#"GET "đơn hàng/{1}""#);
        assert_eq!(accept(&keys, r#"GET "it|""#), r#"GET "it's""#);
        // The next arguments stay.
        assert_eq!(accept(&keys, "GET my| b"), r#"GET "my key" b"#);
    }

    #[test]
    fn an_accepted_key_reads_back_as_the_same_bytes() {
        for key in [
            &b"bin\xff\x00key"[..],
            b"a\r\nb",
            b"tab\t",
            b"\"quoted\"",
            b"it's",
            b"back\\slash",
            b"\\x41",
            b"# note",
            b"",
            "đơn 🦀".as_bytes(),
        ] {
            let key = KvBytes(key.to_vec());
            let line = accept(std::slice::from_ref(&key), "GET |");
            assert_eq!(parse_cli_args(&line).unwrap()[1], key, "{line}");
            assert_eq!(redis_tokens(&line)[1].1, RedisToken::Key, "{line}");
        }
    }

    #[test]
    fn half_typed_escapes_offer_nothing_wrong() {
        let keys = [
            KvBytes(b"bin\xff\x00key".to_vec()),
            KvBytes(b"binx4".to_vec()),
        ];
        for text in [
            r#"GET "bin\"#,
            r#"GET "bin\x"#,
            r#"GET "bin\xf"#,
            r"GET bin\",
        ] {
            assert_eq!(labels(&keys, text, text.len()), [""; 0], "{text}");
        }
        let text = r#"GET "bin\xff"#;
        assert_eq!(
            labels(&keys, text, text.len()),
            [text.get(4..).unwrap(), r#""bin\xff\x00key""#]
        );
        assert_eq!(accept(&keys, r#"GET "binx|""#), "GET binx4");
    }

    #[test]
    fn finds_the_keys_of_a_command() {
        for (line, keys) in [
            ("DEL a b c", &["a", "b", "c"][..]),
            ("MGET a b", &["a", "b"]),
            ("MSET a 1 b 2", &["a", "b"]),
            ("RENAME a b", &["a", "b"]),
            ("SMOVE a b m", &["a", "b"]),
            ("COPY a b DB 1 REPLACE", &["a", "b"]),
            ("EVAL s 2 a b c d", &["a", "b"]),
            ("EVAL s 0 c d", &[]),
            ("EVAL s x a", &[]),
            ("FCALL f 1 a b", &["a"]),
            ("ZUNION 2 a b WEIGHTS 1 2", &["a", "b"]),
            ("ZUNION 3 a WEIGHTS b WEIGHTS 1 2 3", &["a", "WEIGHTS", "b"]),
            ("ZINTERSTORE d 2 a b AGGREGATE SUM", &["d", "a", "b"]),
            ("LMPOP 1 LEFT LEFT", &["LEFT"]),
            ("BITOP AND d a b", &["d", "a", "b"]),
            ("XREAD COUNT 1 STREAMS a b 0 0", &["a", "b"]),
            ("XREAD BLOCK 0 STREAMS a $", &["a"]),
            ("XREAD STREAMS a", &["a"]),
            ("XREADGROUP GROUP streams c STREAMS a >", &["a"]),
            ("OBJECT ENCODING a", &["a"]),
            ("MEMORY USAGE a SAMPLES 5", &["a"]),
            ("XINFO STREAM a FULL COUNT 1", &["a"]),
            ("XGROUP CREATE a g $ MKSTREAM", &["a"]),
            ("JSON.GET a INDENT x $.b", &["a"]),
            ("JSON.SET a $ 1 NX", &["a"]),
            ("SORT a BY b GET c STORE d", &["a", "d"]),
            ("GEOSEARCHSTORE a b FROMMEMBER m BYRADIUS 1 KM", &["a", "b"]),
            ("ZRANGESTORE a b 0 -1", &["a", "b"]),
            ("PFMERGE a b c", &["a", "b", "c"]),
            ("SET EX EX EX 5", &["EX"]),
            ("CONFIG GET a", &[]),
            ("KEYS a", &[]),
            ("PUBLISH a b", &[]),
            ("NOPE a", &[]),
        ] {
            assert_eq!(found(line, RedisToken::Key), keys, "{line}");
        }
    }

    #[test]
    fn offers_keys_only_where_a_key_stands() {
        for text in [
            "DEL a |",
            "MSET a 1 |",
            "RENAME a |",
            "EVAL s 2 a |",
            "XREAD STREAMS |",
            "XREAD STREAMS a | 0 0",
            "object encoding |",
            "BITOP AND d |",
            "JSON.GET |",
        ] {
            assert_eq!(complete(&["key"], text), ["key"], "{text}");
        }
        for text in ["MSET a |", "XREAD STREAMS a |", "HGET a |", "EVAL s 1 a |"] {
            assert_eq!(complete(&["key"], text), [""; 0], "{text}");
        }
    }

    #[test]
    fn an_option_is_an_option_only_where_one_can_stand() {
        use RedisToken::*;
        assert_eq!(
            tokens("SET EX EX ex 5 NX"),
            [
                ("SET", Command),
                ("EX", Key),
                ("EX", String),
                ("ex", Option),
                ("5", Number),
                ("NX", Option),
            ]
        );
        assert_eq!(
            tokens("config GET \"5\" nan"),
            [
                ("config", Command),
                ("GET", Command),
                ("\"5\"", String),
                ("nan", String),
            ]
        );
        assert_eq!(
            tokens("BITFIELD k GET u8 0 OVERFLOW SAT INCRBY u8 0 1 GET u8 1"),
            [
                ("BITFIELD", Command),
                ("k", Key),
                ("GET", Option),
                ("u8", String),
                ("0", Number),
                ("OVERFLOW", Option),
                ("SAT", Option),
                ("INCRBY", Option),
                ("u8", String),
                ("0", Number),
                ("1", Number),
                ("GET", Option),
                ("u8", String),
                ("1", Number),
            ]
        );
        assert_eq!(
            found("CLIENT KILL ID 1 SKIPME no", Option),
            ["ID", "SKIPME", "no"]
        );
        assert_eq!(found("ACL NOPE x", Command), ["ACL"]);
        assert_eq!(found("NOPE x", Command), [""; 0]);
        assert!(tokens("# SET a b").is_empty());
        assert!(tokens(" // SET a b").is_empty());
    }

    #[test]
    fn token_ranges_are_valid_for_unicode_and_unclosed_quotes() {
        for line in [
            "SET đơn:🦀 \"hàng 🦀\" EX 5",
            r#"SET "a\"b" 'c"d' "#,
            r#"GET "a"b'c'd\ e"#,
            r#"SET k "\xff\x0" "#,
            r#"SET k """#,
            "SET\u{a0}k\tv",
        ] {
            let values: Vec<KvBytes> = redis_tokens(line)
                .into_iter()
                .map(|(range, _)| parse_cli_args(&line[range]).unwrap().swap_remove(0))
                .collect();
            assert_eq!(values, parse_cli_args(line).unwrap(), "{line}");
        }
        assert_eq!(
            tokens("SET k \"đơn 🦀"),
            [
                ("SET", RedisToken::Command),
                ("k", RedisToken::Key),
                ("\"đơn 🦀", RedisToken::String),
            ]
        );
        // Every cut of a line, as while typing.
        let line = r#"SET "đ\xff\" 🦀" 'x' EX 5\"#;
        for (end, _) in line.char_indices() {
            redis_tokens(&line[..end]);
            for (at, _) in line[..end].char_indices() {
                complete_redis(&[], &line[..end], at);
            }
        }
    }

    /// Run with `cargo test --release -p manta-app --lib redis_complete -- --ignored --nocapture`.
    #[test]
    #[ignore = "measures time"]
    fn completion_over_a_full_key_tab_is_fast() {
        use crate::keyvalue::keys::{KeyList, MAX_LOADED_KEYS};
        use manta_core::keyvalue::{KvKeyInfo, KvScanPage, KvType};

        let mut list = KeyList::new(":".into());
        let generation = list.begin("*");
        let page = KvScanPage {
            keys: (0..MAX_LOADED_KEYS)
                .map(|n| KvKeyInfo {
                    key: KvBytes(format!("demo:item:{}", n * 7919 % 1_000_003).into_bytes()),
                    kv_type: KvType::String,
                    ttl_ms: None,
                })
                .collect(),
            next_cursor: None,
            examined: 0,
            total_keys: 0,
            restart: false,
        };
        list.push(generation, page, std::time::Instant::now());
        for text in ["GET ", "GET d", "GET demo:item:9", "GET zzz"] {
            let mut times: Vec<_> = (0..101)
                .map(|_| {
                    let start = std::time::Instant::now();
                    std::hint::black_box(complete_redis(list.names(), text, text.len()));
                    start.elapsed()
                })
                .collect();
            times.sort();
            let (median, slowest) = (times[50], times[100]);
            println!("{text:?}: median {median:?}, slowest {slowest:?}, {MAX_LOADED_KEYS} keys");
        }
    }
}
