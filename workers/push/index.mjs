// Lambda's Node runtime supplies AWS SDK v3. Resolve it lazily so local tests
// can import the worker modules without installing a host dependency.
import {consumer} from './consume.mjs';
import {dispatcher} from './dispatch.mjs';
import {dynamoStore} from './store.mjs';

let queueHandler;
let streamHandler;
const failure = id=>console.error('Matrix push batch item requires retry',id);

async function createConsumer() {
  const sdk=await import('@aws-sdk/client-dynamodb');
  const table=process.env.MATRIX_PUSH_TABLE;
  const server=process.env.MATRIX_PUSH_SERVER;
  if (!table || !server) throw Error('Push consumer configuration is incomplete');
  const client=new sdk.DynamoDBClient({});
  const store=dynamoStore({table,request:(operation,input)=>client.send(new sdk[`${operation}Command`](input))});
  return consumer({store,server,onFailure:failure,
    onPermanentFailure:()=>console.error('MATRIX_PUSH_PERMANENT_GATEWAY_FAILURE')});
}

async function createDispatcher() {
  const {SQSClient,SendMessageCommand}=await import('@aws-sdk/client-sqs');
  const QueueUrl=process.env.MATRIX_PUSH_QUEUE_URL;
  if (!QueueUrl) throw Error('Push dispatcher configuration is incomplete');
  const client=new SQSClient({});
  return dispatcher({enqueue:MessageBody=>client.send(new SendMessageCommand({QueueUrl,MessageBody})),onFailure:failure});
}

export async function consume(event) { return (await (queueHandler??=createConsumer()))(event); }
export async function dispatch(event) { return (await (streamHandler??=createDispatcher()))(event); }
