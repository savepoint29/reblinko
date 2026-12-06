import axios from 'axios';
import { RootStore } from '@/store/root';
import { UserStore } from '@/store/user';

// Create axios instance
const axiosInstance = axios.create({
  baseURL: '', // Base URL can be set as needed
  timeout: 5 * 60 * 1000, // 5 minutes for large file uploads
});

// Request interceptor
axiosInstance.interceptors.request.use(
  (config) => {
    // Frozen file call sites use native content transport, never query-token URLs.
    if(config.url && (!config.method || config.method.toLowerCase()==='get')){const url=new URL(config.url,location.origin);if(url.origin===location.origin && url.pathname.startsWith('/api/file/')){config.url='/api/v2/resources/content';config.params={path:url.pathname};}}
    // Get token from UserStore
    const userStore = RootStore.Get(UserStore);
    const token = userStore.tokenData.value?.token;
    
    // If token exists, add it to request headers
    if (token && (!config.url || new URL(config.url,location.origin).origin===location.origin)) {
      config.headers.Authorization = `Bearer ${token}`;
    }
    
    return config;
  },
  (error) => {
    console.error('[Client] Axios request error:', error);
    return Promise.reject(error);
  }
);

// Response interceptor
axiosInstance.interceptors.response.use(
  (response) => {
    return response;
  },
  (error) => {
    console.error('[Client] Axios response error:', error);
    
    // Handle 401 error (unauthorized)
    if (error.response && error.response.status === 401) {
      // You can handle token expiration logic here, such as redirecting to login page
      // window.location.href = '/signin';
    }
    
    return Promise.reject(error);
  }
);

export default axiosInstance;
