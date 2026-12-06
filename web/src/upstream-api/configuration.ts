import {z} from 'zod';
const safeConfig=z.object({
 language:z.string().optional(),theme:z.enum(['light','dark','system']).optional(),themeColor:z.string().optional(),themeForegroundColor:z.string().optional(),fontStyle:z.string().optional(),customTitle:z.string().optional(),signinFooterText:z.string().optional(),customBackgroundUrl:z.string().optional(),timeFormat:z.string().optional(),defaultHomePage:z.string().optional(),toolbarVisibility:z.string().optional(),
 textFoldLength:z.number().optional(),maxHomePageWidth:z.number().optional(),autoArchivedDays:z.number().optional(),
 smallDeviceCardColumns:z.coerce.string().optional(),mediumDeviceCardColumns:z.coerce.string().optional(),largeDeviceCardColumns:z.coerce.string().optional(),
 signinFooterEnabled:z.boolean().optional(),isCloseBackgroundAnimation:z.boolean().optional(),hidePcEditor:z.boolean().optional(),isHiddenMobileBar:z.boolean().optional(),isHideCommentInCard:z.boolean().optional(),isOrderByCreateTime:z.boolean().optional(),isCloseDailyReview:z.boolean().optional(),isAllowRegister:z.boolean().optional(),isAutoArchived:z.boolean().optional()
});
export function configurationValues(value:Record<string,unknown>){return safeConfig.parse(value);}
export function configurationWrite(i:{key:string;value:unknown}){return ['smallDeviceCardColumns','mediumDeviceCardColumns','largeDeviceCardColumns','maxHomePageWidth','textFoldLength','autoArchivedDays'].includes(i.key)?{...i,value:Number(i.value)}:i;}
